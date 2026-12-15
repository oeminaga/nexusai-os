"""
test_exceptions.py - Exception handling: try/except/else/finally, raise, custom exceptions
"""

# Basic try/except
try:
    x = 1 / 0
    assert False, "should raise"
except ZeroDivisionError:
    pass  # expected

# except with variable binding
try:
    int("not_a_number")
except ValueError as e:
    msg = str(e)
    assert len(msg) > 0

# Multiple except clauses
def parse_or_zero(s):
    try:
        return int(s)
    except (ValueError, TypeError):
        return 0

assert parse_or_zero("42") == 42
assert parse_or_zero("bad") == 0
assert parse_or_zero(None) == 0

# finally always runs
log = []
def with_finally(should_raise):
    try:
        log.append("try")
        if should_raise:
            raise RuntimeError("oops")
        log.append("no_raise")
    except RuntimeError:
        log.append("except")
    finally:
        log.append("finally")

with_finally(False)
assert log == ["try", "no_raise", "finally"]

log.clear()
with_finally(True)
assert log == ["try", "except", "finally"]

# else clause (runs only when no exception)
log2 = []
try:
    val = int("10")
except ValueError:
    log2.append("except")
else:
    log2.append("else")
assert log2 == ["else"]

# raise and re-raise
def divide(a, b):
    if b == 0:
        raise ValueError("division by zero")
    return a // b

try:
    divide(1, 0)
    assert False
except ValueError as e:
    assert "zero" in str(e)

# Custom exception class
class KernelError(Exception):
    def __init__(self, code, msg):
        self.code = code
        super().__init__(msg)

try:
    raise KernelError(42, "boot failed")
except KernelError as e:
    assert e.code == 42
    assert "boot" in str(e)

# IndexError
try:
    lst = [1, 2, 3]
    _ = lst[10]
except IndexError:
    pass

# KeyError
try:
    d = {"a": 1}
    _ = d["z"]
except KeyError:
    pass

# AttributeError
try:
    (42).nonexistent_method()
except AttributeError:
    pass

print("PASS: test_exceptions")
