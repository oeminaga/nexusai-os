# `pip` — minimal package install/uninstall/query layer for the device MicroPython VM

- **Source:** `micropython_port/pip.py`
- **Import:** `import pip`
- **Native FFI:** `_os` (used for `os.copy` fallback detection). HTTPS installs are console-only (`pip install https://…`); from Python they raise `NotImplementedError`.
- **Category:** System

## Overview

A minimal pip compatibility layer for the NexusAI OS MicroPython VM. It supports two install
paths: copying a local single-file module into the on-device package directory (`/packages`,
with a `./packages` fallback in the current working directory), and direct HTTPS module
installs, which are available only from the console `pip install https://…` command. Packages copied to
`/packages` remain importable across sessions. A fixed `BUILTINS` tuple names the modules that
are embedded in the image and can be queried but not installed or removed. All operations
are single-`.py`-file based — there is no dependency resolution, no wheel/zip handling, and no
PyPI index support; "install from URL" means one module file fetched over HTTPS.

## Constants and module variables

| Name | Value / Type | Meaning |
|------|--------------|---------|
| `BUILTINS` | `tuple` of `str` (31 entries) | Module names embedded in the kernel image. Reported as `kind: "bundled"` by `install`/`show`; rejected by `uninstall`. Entries: `agent_os`, `asyncio`, `botocore`, `camera`, `cloud`, `cv2`, `demo_native_rag`, `demo_gui_customization`, `elevenlabs`, `gl`, `grpc`, `gui`, `gui_video_player`, `gui_illustration`, `kubernetes`, `langchain`, `lxml`, `nn`, `numpy`, `onnx`, `os`, `pandas`, `pip`, `requests`, `scipy`, `server`, `shapely`, `socket`, `tokenizers`, `wlan`. |

## Functions

### `installed_path(name)`

- **Signature:** `installed_path(name)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `name` | `str` | — | Module name or path; the trailing `.py` and any directory components are stripped by the internal `_module_name()` validator. |

- **Returns:** `str` — absolute path the module would occupy: `<install_dir>/<module>.py`, where `<install_dir>` is `/packages` or `./packages`.
- **Errors:** raises `ValueError` if the derived module name is empty or contains characters other than ASCII letters, digits, or `_`; raises `OSError` if no package directory could be created.
- Note: does not check whether the file actually exists — this is a path computation, not a probe.

### `install(source, name=None)`

- **Signature:** `install(source, name=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `source` | `str` | — | One of: a bundled module name (no `/`, no `.py` suffix — returns immediately), a `https://` URL passed to the kernel shell installer, or a local file path to copy. |
  | `name` | `str` or `None` | `None` | Optional module name override used for URL/local-path installs; defaults to the basename of `source` with `.py` stripped. |

- **Returns:** `dict` — always with keys `name` (module name), `path` (`"embedded"` for bundled, otherwise the `/packages` path), `kind` (`"bundled"` or `"installed"`).
- **Errors:** raises `ValueError` (via `_module_name`) for invalid names; raises `OSError` with the kernel shell output when an HTTPS install fails (detected by the absence of `"pip install: installed "` in the response text).
- On device: HTTPS installs raise `NotImplementedError` (no Python-to-console bridge).
- Intentional CPython difference: no dependency resolution, no version specifiers, single-file modules only.

### `uninstall(name)`

- **Signature:** `uninstall(name)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `name` | `str` | — | Module name (or path/basename) to remove. |

- **Returns:** `True` on success.
- **Errors:** raises `ValueError` if the name resolves to a bundled module (`"bundled modules cannot be removed"`); propagates the `OSError` from `os.remove` if the installed file does not exist.

### `show(name)`

- **Signature:** `show(name)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `name` | `str` | — | Module name (or path/basename) to describe. |

- **Returns:** `dict` — for bundled modules: `{name, path: "embedded", kind: "bundled"}`; for installed modules: `{name, path, kind: "installed", size}` where `size` is `stat[6]` (file size in bytes) from `os.stat`.
- **Errors:** raises `ValueError` for invalid names; propagates the `OSError` from `os.stat` if the module is not installed and not bundled.

### `list()`

- **Signature:** `list()`
- **Parameters:** none.
- **Returns:** sorted `list` of `str` — all bundled module names plus the basenames (`.py` stripped) of every file in the install directory, excluding `__init__.py`. Returns the builtins alone if the install directory cannot be listed.
- **Errors:** none raised directly; directory-listing failures are swallowed.
- Note: deliberately shadows the MicroPython built-in `type` `list` inside this module's namespace; call it as `pip.list()`.

## Classes

None.

## Example

```python
import pip

# Query a module that ships in the kernel image
info = pip.show("numpy")
print(info)  # {'name': 'numpy', 'path': 'embedded', 'kind': 'bundled'}

# Install a local module file so it persists across sessions
result = pip.install("/sdcard/my_module.py")
print(result)  # {'name': 'my_module', 'path': '/packages/my_module.py', 'kind': 'installed'}

# Or install directly from an HTTPS URL (handled by the kernel shell)
# result = pip.install("https://example.com/mod.py")

print(pip.list())     # bundled names + installed .py modules, sorted
pip.uninstall("my_module")
```
