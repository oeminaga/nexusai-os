# `os` — lightweight POSIX-style filesystem/environment shim

- **Source:** `micropython_port/os.py`
- **Import:** `import os`
- **Native FFI:** `_os` (kernel filesystem service)
- **Category:** System

## Overview

A minimal MicroPython implementation of CPython's `os` module, sized for the
libraries that need it on-device (botocore, langchain, etc.). It bridges all
real filesystem work (stat, listdir, mkdir, rename, remove, rmdir, copy) into
the kernel FS through the native `_os` FFI module, and layers a pure-Python
path-handling class and a software `environ` dict on top. There are no feature
gates; everything here works on any build with the kernel filesystem present.
Behavior intentionally differs from CPython: `urandom` is a deterministic
placeholder, `environ` is an in-RAM dict (no real process environment), and
`chdir` only validates against the kernel FS.

## Constants and module variables

| Name | Value / Type | Meaning |
|---|---|---|
| `environ` | `dict` | In-memory environment mapping (starts empty); the only backing store — `getenv`/`putenv` read/write this dict. |
| `name` | `str` = `'posix'` | Platform tag reported to portable libraries. |
| `sep` | `str` = `'/'` | Path component separator. |
| `altsep` | `None` | No alternate separator. |
| `pathsep` | `str` = `':'` | Search-path separator (e.g. `PATH`). |
| `linesep` | `str` = `'\n'` | Line separator. |
| `defpath` | `str` = `':/bin:/usr/bin'` | Default executable search path. |
| `devnull` | `str` = `'/dev/null'` | Null-device path. |
| `path` | `_Path` instance | Path-manipulation facade (see Classes). |

## Functions

### `getenv(key, default=None)`
- **Signature:** `getenv(key, default=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `key` | `str` | — | Environment variable name. |
  | `default` | any | `None` | Value returned when `key` is not present. |

- **Returns:** the value from `os.environ`, or `default`.
- **Errors:** none — misses return `default`.
- Note: backed by the in-RAM `environ` dict only; no real process environment.

### `putenv(key, value)`
- **Signature:** `putenv(key, value)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `key` | `str` | — | Environment variable name. |
  | `value` | any | — | Value to store. |

- **Returns:** `None` (dict assignment).
- **Errors:** none.

### `open(path, mode='r')`
- **Signature:** `open(path, mode='r')`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `path` | `str` | — | File path (EFS2 absolute path; no CWD resolution here). |
  | `mode` | `str` | `'r'` | `r`/`w`/`a`/`x` with optional `b` and/or `+` (`t` accepted as the default). |

- **Returns:** a whole-file file object with `read([n])`, `write(data)`,
  `flush()`, `close()`, and context-manager support (`__enter__`/`__exit__`).
- **Errors:** `OSError(ENOENT)` reading a missing file or writing into a
  missing folder (raised by `open()` itself, not at `close()`),
  `OSError(EACCES)` writing where the FS ACL denies it, `OSError(EEXIST)` for
  `x` on an existing file, `MemoryError` when the file does not fit the
  32 MiB MicroPython heap, `ValueError` on an invalid mode or I/O after
  `close()`.
- This is the port's own builtin (2026-10-26): a whole-file object over the
  `_os` FFI, registered through `MICROPY_PORT_BUILTINS` in `nexusai_mp.c`.
  Stock I/O is enabled for JSON/StringIO, and `mp_builtin_open_obj` aliases to
  this object, so bare `open()` and `io.open` share the same gated behavior.
  Semantics are whole-file: readable modes load the file at open
  (sized from the file since 2026-11-21; the old fixed 1 MiB buffer made
  larger files unreadable); writable modes accumulate in RAM and
  write through on `flush()`/`close()` (append = preload + replace — EFS2
  has no partial write). Writes pass through the same FsWrite capability
  gate and FS ACL as `_os.write_text`. For one-shot whole-file I/O prefer
  the atomic `_os.read_text`/`_os.write_text` — that stays the convention
  for bundled shims; `open()` exists for portability of library code.

### `stat(path_val)`
- **Signature:** `stat(path_val)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `path_val` | `str` | — | Path (relative paths resolved against the module CWD via `path.abspath`). |

- **Returns:** tuple from `_os.stat`; element `[0]` is the mode bitmask (bit `0x8000` = regular file, bit `0x4000` = directory, per the `path.isfile`/`path.isdir` checks).
- **Errors:** propagates the `_os` FFI error (typically `OSError`) when the path does not exist.
- FFI bridge to `_os.stat`.

### `listdir(path_val='.')`
- **Signature:** `listdir(path_val='.')`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `path_val` | `str` | `'.'` | Directory to list (resolved via `path.abspath`). |

- **Returns:** listing from `_os.listdir` (kernel FS).
- **Errors:** propagates the `_os` FFI error on failure.
- FFI bridge to `_os.listdir`.

### `getcwd()`
- **Signature:** `getcwd()`
- **Parameters:** none.
- **Returns:** `str` — the module-level CWD (starts at `'/'`).
- **Errors:** none.
- Note: the CWD is tracked in this module's `_cwd` variable, not by the kernel.

### `chdir(path)`
- **Signature:** `chdir(path)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `path` | `str` | — | Directory to make current. |

- **Returns:** `None`.
- **Errors:** raises `OSError(2)` (ENOENT) if `path` is not an existing directory.
- Note: validates with `_Path().isdir` (kernel stat) before updating the module CWD.

### `mkdir(path_val, mode=0o777, *, dir_fd=None)`
- **Signature:** `mkdir(path_val, mode=0o777, *, dir_fd=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `path_val` | `str` | — | Directory to create (resolved via `path.abspath`). |
  | `mode` | `int` | `0o777` | Ignored — accepted for CPython compatibility. |
  | `dir_fd` | — | `None` | Ignored — accepted for CPython compatibility. |

- **Returns:** result of `_os.mkdir`.
- **Errors:** propagates the `_os` FFI error on failure.
- FFI bridge to `_os.mkdir`; `mode`/`dir_fd` are accepted but not used.

### `makedirs(name, mode=0o777, exist_ok=False)`
- **Signature:** `makedirs(name, mode=0o777, exist_ok=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `name` | `str` | — | Directory path to create recursively. |
  | `mode` | `int` | `0o777` | Ignored — accepted for CPython compatibility. |
  | `exist_ok` | `bool` | `False` | When `True`, do not raise if the leaf directory already exists. |

- **Returns:** `None`.
- **Errors:** re-raises the `_os.mkdir` exception unless `exist_ok=True`.
- Note: creates parent components recursively; a failed parent-mkdir attempt is swallowed internally and retried at the leaf, matching CPython semantics loosely.

### `urandom(n)`
- **Signature:** `urandom(n)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n` | `int` | — | Number of bytes to return. |

- **Returns:** `bytes` of length `n`, every byte `0x42`.
- **Errors:** none.
- **STUB — placeholder.** Returns a fixed `0x42` repeated; this is NOT
  cryptographically random and must not be used for keys/nonces. (Differs
  deliberately from CPython's OS-seeded `os.urandom`.)

### `rename(src, dst)`
- **Signature:** `rename(src, dst)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `src` | `str` | — | Existing path (resolved via `path.abspath`). |
  | `dst` | `str` | — | New path (resolved via `path.abspath`). |

- **Returns:** result of `_os.rename`.
- **Errors:** propagates the `_os` FFI error on failure.
- FFI bridge to `_os.rename`.

### `remove(p)`
- **Signature:** `remove(p)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `p` | `str` | — | File to delete (resolved via `path.abspath`). |

- **Returns:** result of `_os.remove`.
- **Errors:** propagates the `_os` FFI error on failure.
- FFI bridge to `_os.remove`. Files only (use `rmdir` for directories).

### `rmdir(p)`
- **Signature:** `rmdir(p)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `p` | `str` | — | Directory to delete (resolved via `path.abspath`). |

- **Returns:** result of `_os.rmdir`.
- **Errors:** propagates the `_os` FFI error on failure.
- FFI bridge to `_os.rmdir`.

### `copy(src, dst)`
- **Signature:** `copy(src, dst)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `src` | `str` | — | Source file (resolved via `path.abspath`). |
  | `dst` | `str` | — | Destination file (resolved via `path.abspath`). |

- **Returns:** result of `_os.copy`.
- **Errors:** propagates the `_os` FFI error on failure.
- FFI bridge to `_os.copy`. Note: `os.copy` is a MicroPython extension; CPython has `shutil.copy` instead.

## Classes

### `path` (`_Path` instance)

Pure-Python path manipulation facade. All filesystem-touching methods
(`exists`, `isfile`, `isdir`) call back into the module-level `stat` and thus
the kernel FS via `_os`. Paths are always POSIX-style (`/` separator).
Exposed as the module attribute `os.path`; the class itself is private.

Constructor: `path = _Path()` — no parameters, called once at import.

#### `path.basename(p)`
- **Signature:** `basename(p)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `p` | `str` | — | Full path. |

- **Returns:** `str` — the final path component after the last `/` (empty string for trailing-slash paths).

#### `path.dirname(p)`
- **Signature:** `dirname(p)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `p` | `str` | — | Full path. |

- **Returns:** `str` — the directory portion, with trailing slashes stripped (root `/` preserved); `''` if there is no directory part.

#### `path.join(a, *p)`
- **Signature:** `join(a, *p)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | `str` | — | First path component. |
  | `*p` | `str` | — | Additional components; an absolute component resets the result. |

- **Returns:** `str` — the joined path, inserting `/` between components.

#### `path.split(p)`
- **Signature:** `split(p)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `p` | `str` | — | Full path. |

- **Returns:** `(dirname, basename)` tuple — equivalent to `(path.dirname(p), path.basename(p))`.

#### `path.splitext(p)`
- **Signature:** `splitext(p)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `p` | `str` | — | Full path. |

- **Returns:** `(root, ext)` tuple — `ext` includes the leading dot; `('', )`-style root unchanged when the last dot is part of a directory component.

#### `path.exists(p_val)`
- **Signature:** `exists(p_val)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `p_val` | `str` | — | Path to test (resolved via `abspath`). |

- **Returns:** `bool` — `True` if the path stats successfully.
- **Errors:** none — any stat failure returns `False` (bare `except`).

#### `path.isfile(p_val)`
- **Signature:** `isfile(p_val)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `p_val` | `str` | — | Path to test (resolved via `abspath`). |

- **Returns:** `bool` — `True` if the mode from `_os.stat` has the `0x8000` regular-file bit set.
- **Errors:** none — any stat failure returns `False`.

#### `path.isdir(p_val)`
- **Signature:** `isdir(p_val)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `p_val` | `str` | — | Path to test (resolved via `abspath`). |

- **Returns:** `bool` — `True` if the mode from `_os.stat` has the `0x4000` directory bit set.
- **Errors:** none — any stat failure returns `False`.

#### `path.isabs(s)`
- **Signature:** `isabs(s)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `s` | `str` | — | Path to test. |

- **Returns:** `bool` — `True` if `s` starts with `/`.

#### `path.abspath(path)`
- **Signature:** `abspath(path)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `path` | `str` | — | Possibly-relative path. |

- **Returns:** `str` — absolute path: relative inputs are prefixed with `getcwd()`, then `.` and `..` components are normalized away.
- **Errors:** none.

## Example

```python
import os

os.makedirs('/data/models', exist_ok=True)
os.chdir('/data')
print(os.getcwd())            # '/data'
print(os.path.exists('models'))  # True

with open('/data/models/notes.txt', 'w') as f:
    f.write('hello')
print(os.listdir('.'))
os.rename('models/notes.txt', 'models/notes2.txt')
os.remove('models/notes2.txt')
```
