# `hashlib` — SHA-256

- **Source:** `micropython_port/hashlib.py`
- **Import:** `import hashlib`
- **Native FFI:** `_crypto` (the kernel's own SHA-256)
- **Category:** System

## Overview

The CPython interface for SHA-256. It is the only algorithm: `md5`, `sha1` and
the others are not offered. A file can be hashed piece by piece, so its size is
not limited by memory. A `hashlib.py` in the app's own folder or in `/packages`
is imported instead of this one.

## Functions

| Call | Returns | Notes |
|---|---|---|
| `sha256(data=b'')` | hash object | `data` is bytes, bytearray or memoryview. A `str` raises `TypeError`: use `bytes(text, 'utf-8')` |
| `new(name, data=b'')` | hash object | Any name but `sha256` / `sha-256` raises `ValueError` |

`algorithms_available` and `algorithms_guaranteed` are both `('sha256',)`.

## Hash object

| Member | Meaning |
|---|---|
| `update(data)` | Add bytes |
| `digest()` | 32 bytes for the data so far; more can be added afterwards |
| `hexdigest()` | The same as 64 hexadecimal characters |
| `copy()` | An independent copy of the current state |
| `name`, `digest_size`, `block_size` | `'sha256'`, `32`, `64` |

## Example

```python
import hashlib
print(hashlib.sha256(b'abc').hexdigest())
```
