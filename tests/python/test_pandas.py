"""
test_pandas.py - NexusAI OS pandas module tests
Uses the same pandas.py embedded in the kernel port.
"""
import pandas as pd

# ─── Series ───────────────────────────────────────────────────────────────────

s = pd.Series([10, 20, 30, 40, 50])
assert len(s) == 5
assert s[0] == 10
assert s[4] == 50
assert s.size == 5
assert s.shape == (5,)

# aggregations
assert s.sum()  == 150
assert s.mean() == 30.0
assert s.min()  == 10
assert s.max()  == 50
assert s.count() == 5
assert abs(s.std() - 15.811) < 0.01

# median
s2 = pd.Series([1, 2, 3, 4, 5])
assert s2.median() == 3.0
s3 = pd.Series([1, 2, 3, 4])
assert s3.median() == 2.5

# describe
d = s.describe()
assert d['count'] == 5
assert d['mean']  == 30.0
assert d['min']   == 10
assert d['max']   == 50

# arithmetic
a = pd.Series([1, 2, 3])
b = pd.Series([4, 5, 6])
assert list((a + b)._d) == [5, 7, 9]
assert list((b - a)._d) == [3, 3, 3]
assert list((a * 2)._d) == [2, 4, 6]
assert list((b / a)._d) == [4.0, 2.5, 2.0]
assert list((-a)._d)    == [-1, -2, -3]

# head / tail
ht = pd.Series(range(10))
assert len(ht.head(3)) == 3
assert ht.head(3)[0] == 0
assert len(ht.tail(3)) == 3
assert ht.tail(3)[2] == 9

# fillna / dropna
s_na = pd.Series([1, None, 3, None, 5])
filled = s_na.fillna(0)
assert filled[1] == 0
assert filled[3] == 0
dropped = s_na.dropna()
assert len(dropped) == 3

# isnull / notnull
mask = s_na.isnull()
assert mask[1] == True
assert mask[0] == False

# unique / nunique
s_dup = pd.Series([1, 2, 2, 3, 3, 3])
u = s_dup.unique()
assert len(u) == 3
assert s_dup.nunique() == 3

# value_counts
vc = s_dup.value_counts()
assert vc.index[0] == 3   # most frequent
assert vc[0] == 3

# sort_values
s_sort = pd.Series([3, 1, 4, 1, 5, 9, 2, 6])
asc = s_sort.sort_values(ascending=True)
assert asc[0] == 1
assert asc[-1] == 9

desc = s_sort.sort_values(ascending=False)
assert desc[0] == 9

# apply / map
s_app = pd.Series([1, 2, 3, 4])
doubled = s_app.apply(lambda x: x * 2)
assert list(doubled._d) == [2, 4, 6, 8]

mapped = s_app.map({1: 'a', 2: 'b', 3: 'c', 4: 'd'})
assert mapped[0] == 'a'

# between / clip
s_clip = pd.Series([0, 5, 10, 15, 20])
clipped = s_clip.clip(5, 15)
assert clipped[0] == 5
assert clipped[4] == 15

# cumsum
s_cs = pd.Series([1, 2, 3, 4])
cs   = s_cs.cumsum()
assert list(cs._d) == [1.0, 3.0, 6.0, 10.0]

# abs / round
s_neg = pd.Series([-1, -2, 3])
assert list(s_neg.abs()._d) == [1, 2, 3]

s_r = pd.Series([1.456, 2.789, 3.123])
rounded = s_r.round(1)
assert rounded[0] == 1.5

# ─── DataFrame ────────────────────────────────────────────────────────────────

data = {
    'name':  ['Alice', 'Bob', 'Charlie', 'Diana'],
    'age':   [25,      30,   35,         28],
    'score': [85.5,    90.0, 78.3,       92.1],
}
df = pd.DataFrame(data)

assert len(df) == 4
assert df.shape == (4, 2) or df.shape == (4, 3)   # (rows, cols)
assert df.shape == (4, 3)
assert 'name' in df.columns
assert 'age'  in df.columns

# column access
ages = df['age']
assert isinstance(ages, pd.Series)
assert ages.sum() == 118
assert ages.mean() == 29.5

# head / tail
h = df.head(2)
assert len(h) == 2
t = df.tail(2)
assert len(t) == 2

# copy / drop
cp = df.copy()
cp['age']._d[0] = 999
assert df['age'][0] == 25    # original unaffected

dropped = df.drop(columns='score')
assert 'score' not in dropped.columns
assert len(dropped.columns) == 2

# rename
renamed = df.rename(columns={'age': 'years', 'score': 'grade'})
assert 'years' in renamed.columns
assert 'grade' in renamed.columns

# fillna / dropna
df_na = pd.DataFrame({'a': [1, None, 3], 'b': [4, 5, None]})
filled = df_na.fillna(0)
assert filled['a'][1] == 0
assert filled['b'][2] == 0

dropped_rows = df_na.dropna()
assert len(dropped_rows) == 1   # only first row has no NaN

# sort_values
sorted_df = df.sort_values('age')
assert sorted_df['age'][0] == 25

sorted_df_desc = df.sort_values('age', ascending=False)
assert sorted_df_desc['age'][0] == 35

# setitem (add new column)
df2 = df.copy()
df2['senior'] = [x >= 30 for x in df2['age']._d]
assert 'senior' in df2.columns
assert df2['senior'][0] == False
assert df2['senior'][1] == True

# boolean indexing
mask = df['age'] > 28
seniors = df[mask]
assert len(seniors) == 2   # Bob (30) and Charlie (35)

# iterrows
rows_seen = 0
for i, row in df.iterrows():
    assert 'name' in row
    assert 'age'  in row
    rows_seen += 1
assert rows_seen == 4

# apply on axis=1 (row-wise)
row_sums = df.apply(lambda row: row['age'] + row['score'], axis=1)
assert abs(row_sums[0] - (25 + 85.5)) < 0.01

# describe
desc = df.describe()
assert 'age' in desc.columns

# sum / mean on DataFrame
s_sum  = df.sum(axis=0)
s_mean = df.mean(axis=0)
assert s_sum['age']   == 118
assert s_mean['age']  == 29.5

# multi-column select
sub = df[['name', 'age']]
assert 'name' in sub.columns
assert 'score' not in sub.columns

# ─── GroupBy ──────────────────────────────────────────────────────────────────

gdf = pd.DataFrame({
    'dept':   ['eng', 'eng', 'hr', 'hr', 'eng'],
    'salary': [100,   120,   90,   80,   110],
})
g = gdf.groupby('dept')

g_sum = g.sum()
assert len(g_sum) == 2

g_mean = g.mean()
salaries = {row['dept']: row['salary'] for _, row in g_mean.iterrows()}
assert abs(salaries['eng'] - 110.0) < 0.01
assert abs(salaries['hr']  -  85.0) < 0.01

g_count = g.count()
assert len(g_count) == 2

g_min = g.min()
g_max = g.max()
mins = {row['dept']: row['salary'] for _, row in g_min.iterrows()}
assert mins['eng'] == 100

# ─── concat ───────────────────────────────────────────────────────────────────

df_a = pd.DataFrame({'x': [1, 2], 'y': [3, 4]})
df_b = pd.DataFrame({'x': [5, 6], 'y': [7, 8]})
combined = pd.concat([df_a, df_b])
assert len(combined) == 4
assert combined['x'][2] == 5

# Series concat
sa = pd.Series([1, 2, 3])
sb = pd.Series([4, 5, 6])
sc = pd.concat([sa, sb])
assert len(sc) == 6
assert sc[5] == 6

# ─── merge ────────────────────────────────────────────────────────────────────

left  = pd.DataFrame({'id': [1, 2, 3], 'val_l': ['a', 'b', 'c']})
right = pd.DataFrame({'id': [1, 3, 4], 'val_r': ['x', 'z', 'w']})
merged = pd.merge(left, right, on='id')
assert len(merged) == 2    # ids 1 and 3 match
ids = [row['id'] for _, row in merged.iterrows()]
assert 1 in ids and 3 in ids

# ─── get_dummies ──────────────────────────────────────────────────────────────

s_cat = pd.Series(['cat', 'dog', 'cat', 'bird'])
dum   = pd.get_dummies(s_cat)
assert 'cat' in dum.columns or 'dog' in dum.columns

# ─── read_csv (no real FS — verify graceful empty return) ────────────────────

empty = pd.read_csv('/does/not/exist.csv')
assert len(empty) == 0
assert isinstance(empty, pd.DataFrame)

print("PASS: test_pandas")
