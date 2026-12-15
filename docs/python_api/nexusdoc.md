# `nexusdoc` — on-device instructions for the Python shims (RAG-backed handbook lookup)

- **Source:** `micropython_port/nexusdoc.py`
- **Import:** `import nexusdoc`
- **Native FFI:** `_rag` (kernel RAG store; the operator handbook is indexed into it at boot under `/handbook/`)
- **Category:** System

## Overview

`nexusdoc` brings the compiled-in operator handbook into the MicroPython
sandbox so signatures and usage notes are queryable while writing scripts —
in the REPL or from code — without a host connection. It queries the kernel
RAG store (`_rag.query`) and keeps only chunks whose path starts with
`/handbook/`, so user RAG content is never returned. Results are ranked by
the kernel's deterministic lexical hashing (no LLM at query time). The
handbook chunks are re-indexed at boot, so a wiped/empty RAG store fixes
itself on reboot. Console equivalents: `handbook show python-api`,
`handbook search <terms>`.

## Constants and module variables

None.

## Functions

### `help(topic=None, k=8)`

- **Signature:** `help(topic=None, k=8)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `topic` | str or `None` | `None` | Module name (e.g. `"wlan"`), or any natural-language terms. `None` prints a usage pointer. |
  | `k` | int | `8` | Max handbook chunks to fetch from the RAG query (clamped to [1, 12] internally by `search`). |

- **Returns:** `None` (prints to the console).
- **Errors:** Never raises for "not found" (prints a hint). Prints an error
  message if the RAG index is unavailable or the query raises.

### `search(terms, k=6)`

- **Signature:** `search(terms, k=6)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `terms` | str or bytes | — | Module name or natural-language query text. |
  | `k` | int | `6` | Max chunks requested from `_rag.query`; clamped to [1, 12]. |

- **Returns:** `list` of `(path, text)` tuples (`path` is the handbook chunk
  label, e.g. `/handbook/python-api.md`), de-duplicated, handbook-only.
- **Errors:** Raises `RuntimeError` when the native `_rag` module is absent.

## Example

```python
import nexusdoc

nexusdoc.help()                  # usage pointer
nexusdoc.help("wlan")            # quick-reference chunks for the wlan module
nexusdoc.help("connect wifi")    # natural-language terms work too

for path, text in nexusdoc.search("fhir observation", k=4):
    print(path, text)
```
