"""
test_strings.py - String operations
Tests string handling that the kernel CLI and Python scripts rely on.
"""

# Basic strings
s = "hello"
assert s == "hello"
assert len(s) == 5
assert s[0] == "h"
assert s[-1] == "o"
assert s[1:3] == "el"
assert "".join(reversed(s)) == "olleh"  # MicroPython: no step slices

# Concatenation and repetition
assert "foo" + "bar" == "foobar"
assert "ab" * 3 == "ababab"

# Methods
assert "Hello World".lower() == "hello world"
assert "hello world".upper() == "HELLO WORLD"
assert "  hello  ".strip() == "hello"
assert "  hello  ".lstrip() == "hello  "
assert "  hello  ".rstrip() == "  hello"
assert "hello".startswith("hel") == True
assert "hello".endswith("llo") == True
assert "hello world".find("world") == 6
assert "hello".replace("l", "r") == "herro"
assert "a,b,c".split(",") == ["a", "b", "c"]
assert ",".join(["a", "b", "c"]) == "a,b,c"

# Format
assert "val={}".format(42) == "val=42"
assert "{} + {} = {}".format(1, 2, 3) == "1 + 2 = 3"

# Type conversion
assert str(42) == "42"
assert str(3.14)[:4] == "3.14"
assert int("42") == 42
assert int("0xFF", 16) == 255
assert float("3.14") == 3.14

# Membership
assert "ell" in "hello"
assert "xyz" not in "hello"

# Encode/decode (bytes)
b = b"hello"
assert len(b) == 5
assert b[0] == 104   # ord('h')

print("PASS: test_strings")
