"""
test_data_structures.py - Lists, dicts, tuples, sets, bytearray
"""

# --- Lists ---
lst = [3, 1, 4, 1, 5, 9, 2, 6]
assert len(lst) == 8
assert lst[0] == 3
assert lst[-1] == 6

lst_copy = lst[:]
lst_copy.sort()
assert lst_copy == [1, 1, 2, 3, 4, 5, 6, 9]
assert lst == [3, 1, 4, 1, 5, 9, 2, 6]  # original unchanged

lst.append(5)
assert lst[-1] == 5
lst.pop()
assert lst[-1] == 6

assert 9 in lst
assert 99 not in lst

# slicing
assert lst[1:4] == [1, 4, 1]
assert lst[::2] == [3, 4, 5, 2]

# --- Tuples ---
t = (1, 2, 3)
assert t[0] == 1
assert len(t) == 3
a, b, c = t
assert a == 1 and b == 2 and c == 3

# immutable
try:
    t[0] = 99
    assert False, "should have raised TypeError"
except TypeError:
    pass

# --- Dicts ---
d = {"a": 1, "b": 2, "c": 3}
assert d["a"] == 1
assert d.get("b") == 2
assert d.get("z", -1) == -1
assert "c" in d
assert "z" not in d

d["d"] = 4
assert len(d) == 4

del d["a"]
assert "a" not in d
assert len(d) == 3

keys = sorted(d.keys())
assert keys == ["b", "c", "d"]

vals = sorted(d.values())
assert vals == [2, 3, 4]

# --- Bytearray ---
ba = bytearray(b"hello")
assert len(ba) == 5
assert ba[0] == 104  # ord('h')
ba[0] = 72           # 'H'
assert ba == bytearray(b"Hello")

# --- Nested structures ---
matrix = [[1, 2, 3], [4, 5, 6], [7, 8, 9]]
assert matrix[1][2] == 6

flat = [matrix[r][c] for r in range(3) for c in range(3)]
assert flat == list(range(1, 10))

# --- min / max / sum ---
nums = [3, 1, 4, 1, 5, 9, 2, 6]
assert min(nums) == 1
assert max(nums) == 9
assert sum(nums) == 31

# --- sorted / reversed ---
assert sorted([3, 1, 2]) == [1, 2, 3]
assert sorted([3, 1, 2], reverse=True) == [3, 2, 1]
assert list(reversed([1, 2, 3])) == [3, 2, 1]

print("PASS: test_data_structures")
