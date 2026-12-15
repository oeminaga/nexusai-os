"""
test_control_flow.py - Control flow: if/elif/else, for, while, break, continue
These are the primary constructs used in kernel Python scripts.
"""

# if / elif / else
x = 10
if x > 5:
    result = "big"
elif x == 5:
    result = "five"
else:
    result = "small"
assert result == "big"

x = 5
if x > 5:
    result = "big"
elif x == 5:
    result = "five"
else:
    result = "small"
assert result == "five"

# Ternary
v = "yes" if True else "no"
assert v == "yes"

# for loop over range
total = 0
for i in range(5):
    total += i
assert total == 10   # 0+1+2+3+4

# for with enumerate
items = ["a", "b", "c"]
pairs = []
for i, v in enumerate(items):
    pairs.append((i, v))
assert pairs == [(0, "a"), (1, "b"), (2, "c")]

# for with list
squares = []
for n in [1, 2, 3, 4]:
    squares.append(n * n)
assert squares == [1, 4, 9, 16]

# break
found = -1
for i in range(10):
    if i == 5:
        found = i
        break
assert found == 5

# continue
evens = []
for i in range(10):
    if i % 2 != 0:
        continue
    evens.append(i)
assert evens == [0, 2, 4, 6, 8]

# while loop
n = 1
while n < 100:
    n *= 2
assert n == 128

# while with break
count = 0
while True:
    count += 1
    if count == 7:
        break
assert count == 7

# nested for
matrix_sum = 0
for r in range(3):
    for c in range(3):
        matrix_sum += r * 3 + c
assert matrix_sum == 36   # sum(range(9))

# List comprehension
squares = [x * x for x in range(6)]
assert squares == [0, 1, 4, 9, 16, 25]

evens = [x for x in range(20) if x % 2 == 0]
assert evens == [0, 2, 4, 6, 8, 10, 12, 14, 16, 18]

print("PASS: test_control_flow")
