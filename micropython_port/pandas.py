# pandas -- lightweight NexusAI OS implementation for MicroPython bare-metal
# Covers: Series, DataFrame, groupby, merge, concat, read_csv
# Constraints: same MicroPython bare-metal limits as numpy.py

_bsum        = sum
_bmin        = min
_bmax        = max
_babs        = abs
_blist       = list
_blen        = len
_bfloat      = float
_bint        = int
_bstr        = str
_brange      = range
_bzip        = zip
_benumerate  = enumerate
_bisinstance = isinstance
_bsorted     = sorted
_bcallable   = callable
_bprint      = print

NA  = None
NaN = _bfloat('nan')

def _isnumeric(x):
    return _bisinstance(x, (int, float)) and x == x  # NaN != NaN

def _sqrt(x):
    if x <= 0.0:
        return 0.0
    s = _bfloat(x)
    for _ in _brange(48):
        s = (s + x / s) * 0.5
    return s


# ─── Series ───────────────────────────────────────────────────────────────────

class Series:
    def __init__(self, data, name=None, index=None):
        self._d    = _blist(data)
        self.name  = name
        n          = _blen(self._d)
        self.index = index if index is not None else _blist(_brange(n))
        self.shape = (n,)
        self.size  = n
        self.values = self._d
        # infer dtype
        if self._d and all(_bisinstance(x, int) for x in self._d):
            self.dtype = 'int64'
        elif self._d and all(_bisinstance(x, (int, float)) and x == x for x in self._d):
            self.dtype = 'float64'
        else:
            self.dtype = 'object'

    # --- dunder ---
    def __len__(self):          return _blen(self._d)
    def __iter__(self):         return iter(self._d)
    def __contains__(self, x):  return x in self._d

    def __getitem__(self, i):
        if _bisinstance(i, _bstr):
            try:
                return self._d[self.index.index(i)]
            except ValueError:
                raise KeyError(i)
        return self._d[i]

    def __setitem__(self, i, v):
        self._d[i] = v

    def __repr__(self):
        lines = []
        for idx, v in _bzip(self.index[:10], self._d[:10]):
            lines.append(_bstr(idx) + '    ' + _bstr(v))
        if _blen(self._d) > 10:
            lines.append('...')
        if self.name is not None:
            lines.append('Name: ' + _bstr(self.name))
        lines.append('dtype: ' + self.dtype)
        return '\n'.join(lines)

    # --- arithmetic ---
    def _binop(self, o, f):
        od = o._d if _bisinstance(o, Series) else [o] * _blen(self._d)
        return Series([f(a, b) for a, b in _bzip(self._d, od)], name=self.name)

    def __add__(self, o):      return self._binop(o, lambda a, b: a + b)
    def __radd__(self, o):     return self._binop(o, lambda a, b: b + a)
    def __sub__(self, o):      return self._binop(o, lambda a, b: a - b)
    def __rsub__(self, o):     return self._binop(o, lambda a, b: b - a)
    def __mul__(self, o):      return self._binop(o, lambda a, b: a * b)
    def __rmul__(self, o):     return self._binop(o, lambda a, b: b * a)
    def __truediv__(self, o):  return self._binop(o, lambda a, b: a / b)
    def __rtruediv__(self, o): return self._binop(o, lambda a, b: b / a)
    def __neg__(self):
        return Series([-x for x in self._d], name=self.name)

    def __eq__(self, o):  return self._binop(o, lambda a, b: a == b)
    def __ne__(self, o):  return self._binop(o, lambda a, b: a != b)
    def __gt__(self, o):  return self._binop(o, lambda a, b: a > b)
    def __lt__(self, o):  return self._binop(o, lambda a, b: a < b)
    def __ge__(self, o):  return self._binop(o, lambda a, b: a >= b)
    def __le__(self, o):  return self._binop(o, lambda a, b: a <= b)

    # --- aggregations ---
    def _nums(self):
        return [x for x in self._d if _isnumeric(x)]

    def sum(self):
        n = self._nums()
        return _bsum(n)

    def mean(self):
        n = self._nums()
        return _bsum(n) / _blen(n) if n else _bfloat('nan')

    def min(self):
        n = self._nums()
        if not n:
            return None
        m = n[0]
        for x in n:
            if x < m:
                m = x
        return m

    def max(self):
        n = self._nums()
        if not n:
            return None
        m = n[0]
        for x in n:
            if x > m:
                m = x
        return m

    def count(self):
        return _blen([x for x in self._d if x is not None and x == x])

    def std(self, ddof=1):
        n = self._nums()
        k = _blen(n)
        if k < 2:
            return 0.0
        avg = _bsum(n) / k
        denom = k - ddof if k > ddof else 1
        return _sqrt(_bsum((x - avg) ** 2 for x in n) / denom)

    def var(self, ddof=1):
        n = self._nums()
        k = _blen(n)
        if k < 2:
            return 0.0
        avg = _bsum(n) / k
        denom = k - ddof if k > ddof else 1
        return _bsum((x - avg) ** 2 for x in n) / denom

    def median(self):
        n = _bsorted(self._nums())
        if not n:
            return _bfloat('nan')
        mid = _blen(n) // 2
        if _blen(n) % 2 == 0:
            return (n[mid - 1] + n[mid]) / 2.0
        return _bfloat(n[mid])

    def describe(self):
        return Series(
            [self.count(), self.mean(), self.std(), self.min(), self.max()],
            name=self.name,
            index=['count', 'mean', 'std', 'min', 'max'],
        )

    def abs(self):
        return Series([_babs(x) for x in self._d], name=self.name, index=self.index)

    def round(self, decimals=0):
        m = 10 ** decimals
        return Series([_bfloat(_bint(x * m + 0.5)) / m for x in self._d],
                      name=self.name, index=self.index)

    def cumsum(self):
        r = []
        s = 0.0
        for x in self._d:
            s += x
            r.append(s)
        return Series(r, name=self.name, index=self.index)

    # --- selection ---
    def head(self, n=5):
        return Series(self._d[:n], name=self.name, index=self.index[:n])

    def tail(self, n=5):
        return Series(self._d[-n:], name=self.name, index=self.index[-n:])

    def isnull(self):
        return Series(
            [x is None or x != x for x in self._d],
            name=self.name, index=self.index,
        )

    def notnull(self):
        return Series(
            [x is not None and x == x for x in self._d],
            name=self.name, index=self.index,
        )

    def fillna(self, v):
        return Series(
            [v if (x is None or x != x) else x for x in self._d],
            name=self.name, index=self.index,
        )

    def dropna(self):
        pairs = [(i, x) for i, x in _bzip(self.index, self._d)
                 if x is not None and x == x]
        if not pairs:
            return Series([], name=self.name)
        idx  = [p[0] for p in pairs]
        vals = [p[1] for p in pairs]
        return Series(vals, name=self.name, index=idx)

    def unique(self):
        seen = []
        for x in self._d:
            if x not in seen:
                seen.append(x)
        return seen

    def nunique(self):
        return _blen(self.unique())

    def value_counts(self, normalize=False):
        counts = {}
        for x in self._d:
            counts[x] = counts.get(x, 0) + 1
        items = _bsorted(counts.items(), key=lambda kv: -kv[1])
        vals = [kv[1] for kv in items]
        idx  = [kv[0] for kv in items]
        if normalize:
            total = _bsum(vals)
            vals = [v / total for v in vals] if total else vals
        return Series(vals, name=self.name, index=idx)

    def sort_values(self, ascending=True):
        paired = _bsorted(_bzip(self.index, self._d), key=lambda x: x[1],
                          reverse=not ascending)
        idx  = [p[0] for p in paired]
        vals = [p[1] for p in paired]
        return Series(vals, name=self.name, index=idx)

    def sort_index(self, ascending=True):
        paired = _bsorted(_bzip(self.index, self._d), key=lambda x: x[0],
                          reverse=not ascending)
        idx  = [p[0] for p in paired]
        vals = [p[1] for p in paired]
        return Series(vals, name=self.name, index=idx)

    def reset_index(self, drop=False):
        return Series(_blist(self._d), name=self.name)

    def apply(self, func):
        return Series([func(x) for x in self._d], name=self.name, index=self.index)

    def map(self, func_or_dict):
        if _bcallable(func_or_dict):
            return self.apply(func_or_dict)
        return Series([func_or_dict.get(x) for x in self._d],
                      name=self.name, index=self.index)

    def clip(self, lower, upper):
        return Series([_bmax(lower, _bmin(upper, x)) for x in self._d],
                      name=self.name, index=self.index)

    def between(self, lo, hi, inclusive='both'):
        return Series([lo <= x <= hi for x in self._d],
                      name=self.name, index=self.index)

    def str_contains(self, pat):
        return Series([pat in _bstr(x) for x in self._d],
                      name=self.name, index=self.index)

    def tolist(self):
        return _blist(self._d)


# ─── DataFrame ────────────────────────────────────────────────────────────────

class DataFrame:
    def __init__(self, data=None, columns=None):
        if data is None:
            self._d      = {}
            self.columns = _blist(columns or [])
            self._len    = 0
        elif _bisinstance(data, dict):
            self._d      = {k: _blist(v) for k, v in data.items()}
            self.columns = _blist(data.keys())
            lens         = [_blen(v) for v in self._d.values()]
            self._len    = lens[0] if lens else 0
        elif _bisinstance(data, _blist) and data and _bisinstance(data[0], dict):
            cols         = _blist(data[0].keys())
            self.columns = cols
            self._d      = {c: [row.get(c) for row in data] for c in cols}
            self._len    = _blen(data)
        else:
            self._d      = {}
            self.columns = _blist(columns or [])
            self._len    = 0
        self.shape = (self._len, _blen(self.columns))
        self.index = _blist(_brange(self._len))

    def __len__(self):
        return self._len

    def __getitem__(self, col):
        if _bisinstance(col, _bstr):
            return Series(self._d[col], name=col)
        if _bisinstance(col, _blist):
            return DataFrame({c: self._d[c] for c in col})
        if _bisinstance(col, Series):
            # boolean mask
            idx = [i for i, v in _benumerate(col._d) if v]
            return DataFrame({c: [self._d[c][i] for i in idx] for c in self.columns})
        raise KeyError(col)

    def __setitem__(self, col, value):
        if _bisinstance(value, Series):
            self._d[col] = _blist(value._d)
        else:
            self._d[col] = _blist(value)
        if col not in self.columns:
            self.columns.append(col)
        self.shape = (self._len, _blen(self.columns))

    def __repr__(self):
        if not self.columns:
            return 'Empty DataFrame\n[0 rows x 0 columns]'
        hdr   = '   ' + '  '.join(_bstr(c)[:8] for c in self.columns)
        lines = [hdr, '-' * _blen(hdr)]
        for i in _brange(_bmin(self._len, 10)):
            row = _bstr(i) + '  ' + '  '.join(
                _bstr(self._d[c][i])[:8] for c in self.columns
            )
            lines.append(row)
        if self._len > 10:
            lines.append('...')
        lines.append(
            '[' + _bstr(self._len) + ' rows x '
            + _bstr(_blen(self.columns)) + ' columns]'
        )
        return '\n'.join(lines)

    def head(self, n=5):
        return DataFrame({c: self._d[c][:n] for c in self.columns})

    def tail(self, n=5):
        return DataFrame({c: self._d[c][-n:] for c in self.columns})

    def copy(self):
        return DataFrame({c: _blist(self._d[c]) for c in self.columns})

    def describe(self):
        result = {}
        for col in self.columns:
            s = Series(self._d[col], name=col)
            result[col] = [s.count(), s.mean(), s.std(), s.min(), s.max()]
        return DataFrame(result)

    def info(self):
        _bprint('DataFrame: ' + _bstr(self._len) + ' rows, '
                + _bstr(_blen(self.columns)) + ' columns')
        for col in self.columns:
            s = Series(self._d[col])
            _bprint('  ' + _bstr(col) + ': ' + s.dtype)

    def drop(self, columns=None, axis=1):
        if columns is None:
            return self
        if _bisinstance(columns, _bstr):
            columns = [columns]
        new_cols = [c for c in self.columns if c not in columns]
        return DataFrame({c: self._d[c] for c in new_cols})

    def rename(self, columns=None):
        if not columns:
            return self
        new_d    = {}
        new_cols = []
        for c in self.columns:
            nc         = columns.get(c, c)
            new_d[nc]  = self._d[c]
            new_cols.append(nc)
        d         = DataFrame(new_d)
        d.columns = new_cols
        return d

    def fillna(self, value):
        return DataFrame({
            c: [value if (x is None or x != x) else x for x in self._d[c]]
            for c in self.columns
        })

    def dropna(self):
        keep = [
            i for i in _brange(self._len)
            if all(
                self._d[c][i] is not None and self._d[c][i] == self._d[c][i]
                for c in self.columns
            )
        ]
        return DataFrame({c: [self._d[c][i] for i in keep] for c in self.columns})

    def sort_values(self, by, ascending=True):
        if _bisinstance(by, _bstr):
            by = [by]
        idx      = _blist(_brange(self._len))
        key_col  = self._d[by[0]]
        idx.sort(key=lambda i: key_col[i], reverse=not ascending)
        return DataFrame({c: [self._d[c][i] for i in idx] for c in self.columns})

    def reset_index(self, drop=False):
        return self.copy()

    def set_index(self, col):
        new_cols = [c for c in self.columns if c != col]
        d        = DataFrame({c: self._d[c] for c in new_cols})
        d.index  = _blist(self._d[col])
        return d

    def iterrows(self):
        for i in _brange(self._len):
            yield i, {c: self._d[c][i] for c in self.columns}

    def itertuples(self, index=True):
        for i in _brange(self._len):
            row = tuple(self._d[c][i] for c in self.columns)
            yield (i,) + row if index else row

    def apply(self, func, axis=0):
        if axis == 1:
            return Series([
                func({c: self._d[c][i] for c in self.columns})
                for i in _brange(self._len)
            ])
        return DataFrame({c: [func(x) for x in self._d[c]] for c in self.columns})

    def groupby(self, by):
        return _GroupBy(self, by)

    def merge(self, right, on=None, how='inner', left_on=None, right_on=None):
        return merge(self, right, on=on, how=how, left_on=left_on, right_on=right_on)

    def assign(self, **kwargs):
        d = self.copy()
        for col, val in kwargs.items():
            if _bcallable(val):
                d[col] = [val({c: d._d[c][i] for c in d.columns})
                          for i in _brange(d._len)]
            else:
                d[col] = _blist(val)
        return d

    def sum(self, axis=0):
        if axis == 0:
            return Series([Series(self._d[c]).sum() for c in self.columns],
                          index=self.columns)
        return Series([
            _bsum(self._d[c][i] for c in self.columns)
            for i in _brange(self._len)
        ])

    def mean(self, axis=0):
        if axis == 0:
            return Series([Series(self._d[c]).mean() for c in self.columns],
                          index=self.columns)
        n = _blen(self.columns)
        return Series([
            _bsum(self._d[c][i] for c in self.columns) / n if n else 0.0
            for i in _brange(self._len)
        ])

    def min(self, axis=0):
        return Series([Series(self._d[c]).min() for c in self.columns],
                      index=self.columns)

    def max(self, axis=0):
        return Series([Series(self._d[c]).max() for c in self.columns],
                      index=self.columns)


# ─── GroupBy ──────────────────────────────────────────────────────────────────

class _GroupBy:
    def __init__(self, df, by):
        self._df = df
        self._by = [by] if _bisinstance(by, _bstr) else _blist(by)
        self._g  = {}
        for i in _brange(df._len):
            key = tuple(df._d[b][i] for b in self._by)
            if key not in self._g:
                self._g[key] = []
            self._g[key].append(i)

    def agg(self, func):
        rows  = []
        other = [c for c in self._df.columns if c not in self._by]
        for key, idxs in self._g.items():
            row = {b: key[i] for i, b in _benumerate(self._by)}
            for col in other:
                vals = [self._df._d[col][j] for j in idxs]
                if func == 'sum':
                    row[col] = _bsum(vals)
                elif func == 'mean':
                    row[col] = _bsum(vals) / _blen(vals) if vals else 0.0
                elif func == 'count':
                    row[col] = _blen(vals)
                elif func == 'min':
                    row[col] = _bmin(vals)
                elif func == 'max':
                    row[col] = _bmax(vals)
                elif _bcallable(func):
                    row[col] = func(vals)
                else:
                    row[col] = None
            rows.append(row)
        return DataFrame(rows)

    def sum(self):   return self.agg('sum')
    def mean(self):  return self.agg('mean')
    def count(self): return self.agg('count')
    def min(self):   return self.agg('min')
    def max(self):   return self.agg('max')

    def apply(self, func):
        dfs = []
        for key, idxs in self._g.items():
            sub = DataFrame({c: [self._df._d[c][i] for i in idxs]
                             for c in self._df.columns})
            dfs.append(func(sub))
        return concat(dfs)

    def size(self):
        return Series(
            [_blen(v) for v in self._g.values()],
            index=[k[0] if _blen(k) == 1 else k for k in self._g.keys()],
        )


# ─── I/O ──────────────────────────────────────────────────────────────────────

def read_csv(path, sep=',', header=True):
    try:
        try:
            # Device convention: whole-file read via the _os FFI.
            import _os
            text = _os.read_text(path, 1048576)
        except ImportError:
            f    = open(path, 'r')
            text = f.read()
            f.close()
    except Exception:
        return DataFrame()

    lines = [l for l in text.split('\n') if l.strip()]
    if not lines:
        return DataFrame()

    if header:
        cols       = [c.strip() for c in lines[0].split(sep)]
        data_lines = lines[1:]
    else:
        n          = _blen(lines[0].split(sep))
        cols       = [_bstr(i) for i in _brange(n)]
        data_lines = lines

    data = {c: [] for c in cols}
    for line in data_lines:
        parts = line.split(sep)
        for i, c in _benumerate(cols):
            v = parts[i].strip() if i < _blen(parts) else None
            if v is not None:
                try:
                    v = _bint(v)
                except Exception:
                    try:
                        v = _bfloat(v)
                    except Exception:
                        pass
            data[c].append(v)
    return DataFrame(data)


# ─── Utilities ────────────────────────────────────────────────────────────────

def concat(objs, axis=0, ignore_index=False):
    if not objs:
        return DataFrame()
    if _bisinstance(objs[0], Series):
        d = []
        for s in objs:
            d += s._d
        return Series(d)
    if axis == 0:
        cols = objs[0].columns
        data = {c: [] for c in cols}
        for df in objs:
            for c in cols:
                data[c] += df._d.get(c, [None] * df._len)
        return DataFrame(data)
    else:
        data = {}
        for df in objs:
            for c in df.columns:
                data[c] = df._d[c]
        return DataFrame(data)


def merge(left, right, on=None, how='inner', left_on=None, right_on=None):
    if on:
        left_on = right_on = on
    rows = []
    for i in _brange(left._len):
        lv = left._d[left_on][i]
        for j in _brange(right._len):
            if lv == right._d[right_on][j]:
                row = {c: left._d[c][i] for c in left.columns}
                for c in right.columns:
                    if c == right_on:
                        continue
                    key       = c + '_right' if c in left.columns else c
                    row[key]  = right._d[c][j]
                rows.append(row)
    return DataFrame(rows)


def get_dummies(df, columns=None):
    if _bisinstance(df, Series):
        cats = df.unique()
        data = {_bstr(cat): [1 if x == cat else 0 for x in df._d] for cat in cats}
        return DataFrame(data)
    cols = columns or df.columns
    result = df.copy()
    for col in cols:
        cats = Series(df._d[col]).unique()
        for cat in cats:
            result[_bstr(col) + '_' + _bstr(cat)] = [
                1 if x == cat else 0 for x in df._d[col]
            ]
        result = result.drop(columns=col)
    return result
