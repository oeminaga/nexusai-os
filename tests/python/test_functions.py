"""
test_functions.py - Functions, closures, defaults, *args, recursion
"""

# Basic function
def add(a, b):
    return a + b

assert add(2, 3) == 5
assert add(-1, 1) == 0

# Default arguments
def greet(name, prefix="Hello"):
    return prefix + " " + name

assert greet("World") == "Hello World"
assert greet("World", "Hi") == "Hi World"

# Multiple return values via tuple
def divmod_manual(a, b):
    return a // b, a % b

q, r = divmod_manual(17, 5)
assert q == 3
assert r == 2

# Recursion: factorial
def factorial(n):
    if n <= 1:
        return 1
    return n * factorial(n - 1)

assert factorial(0) == 1
assert factorial(1) == 1
assert factorial(5) == 120
assert factorial(10) == 3628800

# Recursion: fibonacci
def fib(n):
    if n <= 1:
        return n
    return fib(n - 1) + fib(n - 2)

assert fib(0) == 0
assert fib(1) == 1
assert fib(7) == 13
assert fib(10) == 55

# Higher-order functions
def apply(func, value):
    return func(value)

assert apply(lambda x: x * 2, 5) == 10
assert apply(lambda x: x ** 2, 4) == 16

# Closure
def make_counter(start=0):
    count = [start]
    def inc():
        count[0] += 1
        return count[0]
    return inc

c = make_counter(10)
assert c() == 11
assert c() == 12
assert c() == 13

# *args
def sum_all(*args):
    return sum(args)

assert sum_all(1, 2, 3) == 6
assert sum_all(10) == 10
assert sum_all() == 0

# **kwargs
def describe(**kwargs):
    return sorted(kwargs.items())

result = describe(name="edge", version=1)
assert result == [("name", "edge"), ("version", 1)]

print("PASS: test_functions")
