"""
test_arithmetic.py - Basic arithmetic and numeric types
Tests the fundamental operations that nexusai_micropython_exec() must handle.
"""

# Integer arithmetic
assert 1 + 1 == 2
assert 10 - 3 == 7
assert 4 * 5 == 20
assert 10 // 3 == 3
assert 10 % 3 == 1
assert 2 ** 8 == 256
assert -5 + 5 == 0

# Float arithmetic
assert 1.5 + 0.5 == 2.0
assert 3.0 / 2 == 1.5
assert abs(0.1 + 0.2 - 0.3) < 1e-6

# Integer division edge cases
assert 7 // 2 == 3
assert -7 // 2 == -4     # floor division
assert 7 % 2 == 1
assert -7 % 2 == 1       # MicroPython follows Python semantics

# Bitwise
assert 0b1010 & 0b1100 == 0b1000
assert 0b1010 | 0b1100 == 0b1110
assert 0b1010 ^ 0b1100 == 0b0110
assert ~0 == -1
assert 1 << 4 == 16
assert 256 >> 4 == 16

# Comparison
assert (3 > 2) == True
assert (2 >= 2) == True
assert (1 < 2) == True
assert (1 != 2) == True
assert (2 == 2) == True

print("PASS: test_arithmetic")
