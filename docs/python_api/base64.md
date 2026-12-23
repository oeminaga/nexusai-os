# `base64` — base64 text encoding

- **Source:** `micropython_port/base64.py`
- **Import:** `import base64`
- **Native FFI:** none (uses the built-in `binascii`)
- **Category:** System

## Overview

The base64 functions of CPython's module. There is no base32, base85 or
file interface. A `base64.py` in the app's own folder or in `/packages` is
imported instead of this one.

## Functions

| Call | Returns |
|---|---|
| `b64encode(s, altchars=None)` | bytes, no line break; `altchars` replaces `+` and `/` |
| `b64decode(s, altchars=None)` | bytes; `s` is bytes or `str`. Wrong padding raises `ValueError` |
| `standard_b64encode(s)`, `standard_b64decode(s)` | the same without `altchars` |
| `urlsafe_b64encode(s)`, `urlsafe_b64decode(s)` | with `-` and `_` instead of `+` and `/` |

## Example

```python
import base64
print(base64.b64encode(b'hello'))      # b'aGVsbG8='
print(base64.b64decode('aGVsbG8='))    # b'hello'
```
