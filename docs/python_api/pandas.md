# `pandas` — lightweight Series/DataFrame data-frame library for MicroPython

- **Source:** `micropython_port/pandas.py`
- **Import:** `import pandas`
- **Native FFI:** none — pure Python
- **Category:** Data

## Overview

A from-scratch, pure-Python subset of the CPython pandas API, sized for the
MicroPython bare-metal VM on NexusAI OS. It provides `Series`, `DataFrame`,
group-by aggregation, merge/concat, CSV loading, and one-hot encoding, built
directly on MicroPython lists and dicts — there is no FFI bridge and no
kernel-service dependency. Missing values are represented as `None` (aliased
as `NA`) or `float('nan')` (aliased as `NaN`); the file notes it shares the
same bare-metal resource limits as `numpy.py`. Behavior intentionally differs
from CPython pandas: dtype inference is coarse (`'int64'`/`'float64'`/`'object'`
strings only), `read_csv` returns an empty `DataFrame` instead of raising on
file errors, and most index-alignment semantics are ignored (operations align
positionally).

## Constants and module variables

| Name | Value / Type | Meaning |
|---|---|---|
| `NA` | `None` | Missing-value sentinel (CPython pandas `pd.NA` analog). |
| `NaN` | `float('nan')` | Not-a-Number sentinel (CPython pandas `pd.NaN` analog). |

## Functions

### `read_csv(path, sep=',', header=True)`
- **Signature:** `read_csv(path, sep=',', header=True)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `path` | str | — | Filesystem path of the CSV file (device VFS). |
  | `sep` | str | `','` | Field separator character. |
  | `header` | bool | `True` | If `True`, first line is column names; if `False`, columns are named `'0'`, `'1'`, … |

- **Returns:** `DataFrame` with string column names and per-field values auto-converted to `int`, then `float`, then left as `str`.
- **Errors:** does not raise on I/O failure — any exception opening/reading the file, or an empty/all-blank file, returns an empty `DataFrame`. Rows with fewer fields than columns pad with `None`.
- Note: pure-Python parser; no streaming, the whole file is read into memory. On the device the file is read through `_os.read_text(path, 1048576)` (at most 1 MiB); `open()`/`read()` is used only where `_os` is absent (host).

### `concat(objs, axis=0, ignore_index=False)`
- **Signature:** `concat(objs, axis=0, ignore_index=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `objs` | list | — | List of `Series` or `DataFrame` objects. Empty list returns an empty `DataFrame`. |
  | `axis` | int | `0` | `0` = stack rows (vertical); `1` = place frames side by side (column union). Ignored for Series input. |
  | `ignore_index` | bool | `False` | Accepted for API compatibility but **not implemented** — result index is always a fresh `RangeIndex`-style list. |

- **Returns:** concatenated `Series` (if `objs[0]` is a `Series`) or `DataFrame`.
- **Errors:** none raised; missing columns in a row-wise concat are padded with `None`.
- Note: vertical concat uses only the columns of `objs[0]`; extra columns in later frames are dropped.

### `merge(left, right, on=None, how='inner', left_on=None, right_on=None)`
- **Signature:** `merge(left, right, on=None, how='inner', left_on=None, right_on=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `left` | DataFrame | — | Left frame. |
  | `right` | DataFrame | — | Right frame. |
  | `on` | str | `None` | Column name to join on in both frames; sets `left_on = right_on = on`. |
  | `how` | str | `'inner'` | Accepted but **only inner join is implemented** — unmatched rows from either side are dropped silently. |
  | `left_on` | str | `None` | Left join key column. |
  | `right_on` | str | `None` | Right join key column. |

- **Returns:** new `DataFrame` with matched rows combined; the right join key is omitted, and right columns whose names collide with left columns are suffixed `_right`.
- **Errors:** `KeyError` from dict lookup if `on`/`left_on`/`right_on` names a missing column. If no key arguments are given, `left_on`/`right_on` are `None` and the lookup fails accordingly.
- Note: nested-loop O(n·m) join; also exposed as `DataFrame.merge`.

### `get_dummies(df, columns=None)`
- **Signature:** `get_dummies(df, columns=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `df` | DataFrame or Series | — | Input data to one-hot encode. |
  | `columns` | list | `None` | For DataFrame input, the column names to encode; defaults to all columns. Ignored for Series input. |

- **Returns:** `DataFrame` of 0/1 indicator columns. Series input yields one column per unique value; DataFrame input replaces each encoded column with `'<col>_<category>'` columns and drops the original.
- **Errors:** none raised.
- Note: category columns are named by stringifying the unique values.

## Classes

### `Series`

One-dimensional labeled array backed by a plain list. Labels (`index`) are
positional lists, not a real Index type.

Constructor: `Series(data, name=None, index=None)`

| Name | Type | Default | Description |
|---|---|---|---|
| `data` | iterable | — | Values; copied into a list. |
| `name` | any | `None` | Series name, carried through most operations. |
| `index` | list | `None` | Label list; defaults to `range(len(data))`. |

Public attributes set by the constructor: `name`, `index`, `shape` (`(n,)`),
`size`, `values` (alias of the backing list), and `dtype` (`'int64'` if all
values are `int`, `'float64'` if all numeric, else `'object'`).

Dunder behavior worth noting: `s[i]` accepts an integer position or a string
label (label lookup raises `KeyError` if absent); arithmetic and comparisons
(`+ - * /`, negation, `== != > < >= <=`) operate element-wise against another
`Series` or a scalar broadcast over the whole series, returning a new
`Series`; `len(s)`, `iter(s)`, and `x in s` work as expected; `repr` shows at
most the first 10 rows plus `Name:` and `dtype:` lines.

#### `sum()`
- **Signature:** `sum()`
- **Parameters:** none.
- **Returns:** sum of the numeric (int/float, non-NaN) values.
- **Errors:** none; non-numeric values are skipped.

#### `mean()`
- **Signature:** `mean()`
- **Parameters:** none.
- **Returns:** arithmetic mean of numeric values; `float('nan')` if there are none.
- **Errors:** none.

#### `min()`
- **Signature:** `min()`
- **Parameters:** none.
- **Returns:** smallest numeric value; `None` if no numeric values.
- **Errors:** none.

#### `max()`
- **Signature:** `max()`
- **Parameters:** none.
- **Returns:** largest numeric value; `None` if no numeric values.
- **Errors:** none.

#### `count()`
- **Signature:** `count()`
- **Parameters:** none.
- **Returns:** number of values that are not `None` and not NaN.
- **Errors:** none.

#### `std(ddof=1)`
- **Signature:** `std(ddof=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `ddof` | int | `1` | Delta degrees of freedom; denominator is `k - ddof` (clamped to 1 if `k <= ddof`). |

- **Returns:** sample standard deviation via a pure-Python Newton-iteration `sqrt`; `0.0` when fewer than 2 numeric values.
- **Errors:** none.

#### `var(ddof=1)`
- **Signature:** `var(ddof=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `ddof` | int | `1` | Delta degrees of freedom; denominator is `k - ddof` (clamped to 1 if `k <= ddof`). |

- **Returns:** sample variance; `0.0` when fewer than 2 numeric values.
- **Errors:** none.

#### `median()`
- **Signature:** `median()`
- **Parameters:** none.
- **Returns:** median of numeric values (average of the two middle values for an even count); `float('nan')` if empty.
- **Errors:** none.

#### `describe()`
- **Signature:** `describe()`
- **Parameters:** none.
- **Returns:** a 5-row `Series` with index `['count', 'mean', 'std', 'min', 'max']`.
- **Errors:** none.

#### `abs()`
- **Signature:** `abs()`
- **Parameters:** none.
- **Returns:** new `Series` with absolute values, preserving name and index.
- **Errors:** none.

#### `round(decimals=0)`
- **Signature:** `round(decimals=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `decimals` | int | `0` | Digits after the decimal point. |

- **Returns:** new `Series` of floats rounded half-up (`int(x*m + 0.5)/m` with `m = 10**decimals`), preserving name and index.
- **Errors:** none.

#### `cumsum()`
- **Signature:** `cumsum()`
- **Parameters:** none.
- **Returns:** new `Series` of the running total (float accumulator; works only for numeric data).
- **Errors:** none.

#### `head(n=5)`
- **Signature:** `head(n=5)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n` | int | `5` | Number of leading rows. |

- **Returns:** new `Series` with the first `n` values and matching index slice.
- **Errors:** none.

#### `tail(n=5)`
- **Signature:** `tail(n=5)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n` | int | `5` | Number of trailing rows. |

- **Returns:** new `Series` with the last `n` values and matching index slice.
- **Errors:** none.

#### `isnull()`
- **Signature:** `isnull()`
- **Parameters:** none.
- **Returns:** boolean `Series` — `True` where value is `None` or NaN.
- **Errors:** none.

#### `notnull()`
- **Signature:** `notnull()`
- **Parameters:** none.
- **Returns:** boolean `Series` — negation of `isnull()`.
- **Errors:** none.

#### `fillna(v)`
- **Signature:** `fillna(v)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `v` | any | — | Replacement value for `None`/NaN entries. |

- **Returns:** new `Series` with missing values replaced; non-missing values pass through.
- **Errors:** none.

#### `dropna()`
- **Signature:** `dropna()`
- **Parameters:** none.
- **Returns:** new `Series` without `None`/NaN values, keeping the original labels of the surviving rows.
- **Errors:** none.

#### `unique()`
- **Signature:** `unique()`
- **Parameters:** none.
- **Returns:** plain `list` of first-occurrence-ordered unique values.
- **Errors:** none.

#### `nunique()`
- **Signature:** `nunique()`
- **Parameters:** none.
- **Returns:** count of unique values.
- **Errors:** none.

#### `value_counts(normalize=False)`
- **Signature:** `value_counts(normalize=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `normalize` | bool | `False` | If `True`, return fractions of the total instead of raw counts. |

- **Returns:** `Series` of counts (or fractions) sorted descending, indexed by the values.
- **Errors:** none.

#### `sort_values(ascending=True)`
- **Signature:** `sort_values(ascending=True)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `ascending` | bool | `True` | Sort direction. |

- **Returns:** new `Series` sorted by value, labels carried along.
- **Errors:** none.

#### `sort_index(ascending=True)`
- **Signature:** `sort_index(ascending=True)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `ascending` | bool | `True` | Sort direction. |

- **Returns:** new `Series` sorted by label, values carried along.
- **Errors:** none.

#### `reset_index(drop=False)`
- **Signature:** `reset_index(drop=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `drop` | bool | `False` | Accepted for API compatibility; **not implemented** — result always gets a positional index. |

- **Returns:** a copy as a new `Series` with default positional index.
- **Errors:** none.

#### `apply(func)`
- **Signature:** `apply(func)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `func` | callable | — | Function applied to each value. |

- **Returns:** new `Series` of `func(x)` per value, preserving name and index.
- **Errors:** none (exceptions from `func` propagate).

#### `map(func_or_dict)`
- **Signature:** `map(func_or_dict)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `func_or_dict` | callable or dict | — | Callable applied per value, or dict whose `.get(x)` supplies each result. |

- **Returns:** new `Series` (via `apply` for callables), preserving name and index. Dict lookups with no match yield `None`.
- **Errors:** none.

#### `clip(lower, upper)`
- **Signature:** `clip(lower, upper)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `lower` | number | — | Values below this are replaced by it. |
  | `upper` | number | — | Values above this are replaced by it. |

- **Returns:** new `Series` clamped to `[lower, upper]`, preserving name and index.
- **Errors:** none.

#### `between(lo, hi, inclusive='both')`
- **Signature:** `between(lo, hi, inclusive='both')`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `lo` | number | — | Lower bound. |
  | `hi` | number | — | Upper bound. |
  | `inclusive` | str | `'both'` | Accepted for API compatibility but **not implemented** — bounds are always inclusive on both ends. |

- **Returns:** boolean `Series`, preserving name and index.
- **Errors:** none.

#### `str_contains(pat)`
- **Signature:** `str_contains(pat)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `pat` | str | — | Substring to search for. |

- **Returns:** boolean `Series` — `True` where the stringified value contains `pat`. This is the shim's replacement for CPython pandas' `.str.contains`.
- **Errors:** none.

#### `tolist()`
- **Signature:** `tolist()`
- **Parameters:** none.
- **Returns:** plain `list` copy of the values.
- **Errors:** none.

### `DataFrame`

Two-dimensional column-oriented table: each column is a list in `self._d`,
keyed by column name. Constructor accepts a dict of column→list or a list of
row dicts.

Constructor: `DataFrame(data=None, columns=None)`

| Name | Type | Default | Description |
|---|---|---|---|
| `data` | dict or list | `None` | Dict of column name → list of values, or list of row dicts (columns taken from the first row's keys). |
| `columns` | list | `None` | Column names for empty construction (or when `data` is neither a dict nor a list-of-dicts). |

Public attributes: `columns` (list), `shape` (`(rows, cols)`), `index`
(positional list of row labels). Dunder behavior: `df['col']` returns a
`Series`; `df[['a','b']]` returns a sub-`DataFrame`; `df[boolean_series]`
filters rows by a boolean mask; `df['new'] = iterable_or_Series` adds/replaces
a column; `len(df)` is the row count.

#### `head(n=5)`
- **Signature:** `head(n=5)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n` | int | `5` | Number of leading rows. |

- **Returns:** new `DataFrame` with the first `n` rows of every column.
- **Errors:** none.

#### `tail(n=5)`
- **Signature:** `tail(n=5)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n` | int | `5` | Number of trailing rows. |

- **Returns:** new `DataFrame` with the last `n` rows of every column.
- **Errors:** none.

#### `copy()`
- **Signature:** `copy()`
- **Parameters:** none.
- **Returns:** new `DataFrame` with shallow-copied column lists.
- **Errors:** none.

#### `describe()`
- **Signature:** `describe()`
- **Parameters:** none.
- **Returns:** new `DataFrame` with one row per column holding `[count, mean, std, min, max]` computed via `Series`.
- **Errors:** none.

#### `info()`
- **Signature:** `info()`
- **Parameters:** none.
- **Returns:** `None`; prints row/column counts and per-column inferred dtype to the console.
- **Errors:** none.

#### `drop(columns=None, axis=1)`
- **Signature:** `drop(columns=None, axis=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `columns` | str or list | `None` | Column name(s) to remove; `None` returns the frame unchanged. |
  | `axis` | int | `1` | Accepted for API compatibility; only column drop (`axis=1`) is meaningful here. |

- **Returns:** new `DataFrame` without the named columns.
- **Errors:** none.

#### `rename(columns=None)`
- **Signature:** `rename(columns=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `columns` | dict | `None` | Mapping of old column name → new column name; unmapped names are kept. |

- **Returns:** new `DataFrame` with renamed columns.
- **Errors:** none.

#### `fillna(value)`
- **Signature:** `fillna(value)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `value` | any | — | Replacement for `None`/NaN cells. |

- **Returns:** new `DataFrame` with missing cells replaced across all columns.
- **Errors:** none.

#### `dropna()`
- **Signature:** `dropna()`
- **Parameters:** none.
- **Returns:** new `DataFrame` keeping only rows where no column has a `None`/NaN cell.
- **Errors:** none.

#### `sort_values(by, ascending=True)`
- **Signature:** `sort_values(by, ascending=True)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `by` | str or list | — | Column name(s) to sort by; only the first element is used as the sort key. |
  | `ascending` | bool | `True` | Sort direction. |

- **Returns:** new `DataFrame` with all columns reordered together by the key column. Row index is reset to positional.
- **Errors:** `KeyError` if `by` names a missing column.

#### `reset_index(drop=False)`
- **Signature:** `reset_index(drop=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `drop` | bool | `False` | Accepted for API compatibility; **not implemented** — always returns a copy with a positional index. |

- **Returns:** new `DataFrame` copy.
- **Errors:** none.

#### `set_index(col)`
- **Signature:** `set_index(col)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `col` | str | — | Column to promote to the frame's index. |

- **Returns:** new `DataFrame` without `col` as a data column, with `index` set to that column's values. The column is not re-usable as data afterward (it is removed from `columns`).
- **Errors:** none (missing column yields an empty data dict plus the index assignment fails silently to a `KeyError` only on later access — treat `col` as required).

#### `iterrows()`
- **Signature:** `iterrows()`
- **Parameters:** none.
- **Returns:** generator yielding `(index, {column: value})` per row.
- **Errors:** none.

#### `itertuples(index=True)`
- **Signature:** `itertuples(index=True)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `index` | bool | `True` | If `True`, prepend the row index to each tuple. |

- **Returns:** generator yielding row value tuples (optionally prefixed with the row index).
- **Errors:** none.

#### `apply(func, axis=0)`
- **Signature:** `apply(func, axis=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `func` | callable | — | With `axis=0`, applied to each cell of every column; with `axis=1`, applied once per row to a row dict. |
  | `axis` | int | `0` | `0` = column-wise (cell mapping), `1` = row-wise. |

- **Returns:** `DataFrame` for `axis=0`, `Series` of per-row results for `axis=1`.
- **Errors:** none (exceptions from `func` propagate).

#### `groupby(by)`
- **Signature:** `groupby(by)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `by` | str or list | — | Column name(s) to group by. |

- **Returns:** `_GroupBy` object (exposed via this method; see below).
- **Errors:** none.

#### `merge(right, on=None, how='inner', left_on=None, right_on=None)`
- **Signature:** `merge(right, on=None, how='inner', left_on=None, right_on=None)`
- **Parameters:** identical to the module-level `merge`, with `self` as `left`.
- **Returns:** see module-level `merge`.
- **Errors:** see module-level `merge`.

#### `assign(**kwargs)`
- **Signature:** `assign(**kwargs)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `kwargs` | keyword args | — | New column name → value. A callable receives a row dict and its return value becomes the cell value; otherwise the value must be a list matching the row count. |

- **Returns:** new `DataFrame` (copy) with the additional/replaced columns.
- **Errors:** none.

#### `sum(axis=0)`
- **Signature:** `sum(axis=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `axis` | int | `0` | `0` = per-column sums; `1` = per-row sums across columns. |

- **Returns:** `Series` — per-column sums (indexed by column names) or per-row sums.
- **Errors:** none; non-numeric cells are skipped via `Series.sum` semantics.

#### `mean(axis=0)`
- **Signature:** `mean(axis=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `axis` | int | `0` | `0` = per-column means; `1` = per-row means across columns. |

- **Returns:** `Series` of means. Per-row mean is `0.0` when the frame has no columns.
- **Errors:** none.

#### `min(axis=0)`
- **Signature:** `min(axis=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `axis` | int | `0` | Accepted; only per-column min is implemented (parameter ignored). |

- **Returns:** `Series` of per-column minima, indexed by column names.
- **Errors:** none.

#### `max(axis=0)`
- **Signature:** `max(axis=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `axis` | int | `0` | Accepted; only per-column max is implemented (parameter ignored). |

- **Returns:** `Series` of per-column maxima, indexed by column names.
- **Errors:** none.

### `_GroupBy` (returned by `DataFrame.groupby`)

Not exported at module level, but it is the object all `groupby` calls return,
so its public methods are documented here. Groups rows by one or more key
columns; grouping is eager at construction.

#### `agg(func)`
- **Signature:** `agg(func)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `func` | str or callable | — | One of `'sum'`, `'mean'`, `'count'`, `'min'`, `'max'`, or a callable receiving the group's value list. Unknown strings produce `None` per cell. |

- **Returns:** `DataFrame` with one row per group: key columns first, then one aggregated column per non-key column.
- **Errors:** none.

#### `sum()`
- **Signature:** `sum()`
- **Parameters:** none.
- **Returns:** `agg('sum')` — per-group column sums.
- **Errors:** none.

#### `mean()`
- **Signature:** `mean()`
- **Parameters:** none.
- **Returns:** `agg('mean')` — per-group column means (`0.0` for empty groups).
- **Errors:** none.

#### `count()`
- **Signature:** `count()`
- **Parameters:** none.
- **Returns:** `agg('count')` — per-group value counts.
- **Errors:** none.

#### `min()`
- **Signature:** `min()`
- **Parameters:** none.
- **Returns:** `agg('min')` — per-group column minima (builtin `min`, so non-numeric values compare directly).
- **Errors:** none.

#### `max()`
- **Signature:** `max()`
- **Parameters:** none.
- **Returns:** `agg('max')` — per-group column maxima.
- **Errors:** none.

#### `apply(func)`
- **Signature:** `apply(func)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `func` | callable | — | Applied to each group as a sub-`DataFrame`; the return value (a `DataFrame`) is collected. |

- **Returns:** `concat` of the per-group results.
- **Errors:** none (exceptions from `func` propagate).

#### `size()`
- **Signature:** `size()`
- **Parameters:** none.
- **Returns:** `Series` of group row counts, indexed by the group key (single keys unwrapped from the tuple; multi-column keys stay tuples).
- **Errors:** none.

## Example

```python
import pandas

# Build from a dict of columns
df = pandas.DataFrame({
    'dept':  ['icu', 'icu', 'er'],
    'score': [92, 87, 74],
})

# Group + aggregate
g = df.groupby('dept').mean()
print(g)

# Filter + stats
high = df[df['score'] > 80]
print(high['score'].describe())

# Load and combine
other = pandas.read_csv('/data/more.csv')
merged = pandas.merge(df, other, on='dept')
print(merged.head())
```
