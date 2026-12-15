# `agent_os` — autonomous tool-builder agent and knowledge index

- **Source:** `micropython_port/agent_os.py`
- **Import:** `import agent_os`
- **Native FFI:** `_llm`, `_os`, `_audit`, `_rag` (optional), `_agent`, `_crypto`, `_time` (lazily imported)
- **Category:** Agent & AI

## Overview

`agent_os` is the on-device autonomous agent: given a plain-English description it
finds an existing tool whose stored intent matches (keyword-overlap scoring against
the registry and built-ins), or calls the cloud/on-device LLM bridge (`_llm.chat`,
configured via the `llm remote …` CLI) to generate a fresh MicroPython tool,
validates it against an import allowlist and dangerous-token scan, writes it to
`/tools/<name>.py` (SHA-256-pinned in a JSON registry), and registers it. It also
exposes `KnowledgeIndex`, a Python wrapper around the kernel-native hybrid
vector/graph RAG store (`_rag`), and `answer()`, a RAG-grounded question
answering helper with local/remote system-prompt selection.

Mutating operations (`request`, `remove`) require the `ManageAgents` capability via
the `_agent` FFI; the permission check fails closed if the FFI is unavailable. The
native RAG index is optional at build time — importing `_rag` is wrapped in
`try/except`, and `KnowledgeIndex` construction raises `RuntimeError` when the
index is absent. Audit breadcrumbs are best-effort via `_audit.log()` and never
raise. The module is frozen into the kernel image by `nexusai_mp.c`
(`agent_os_src.h`) and persists registry state to `/tools/registry.json`.

## Constants and module variables

| Name | Value / Type | Meaning |
|---|---|---|
| `TOOLS_DIR` | `"/tools"` (`str`) | Directory where generated tool sources are written. |
| `REGISTRY_PATH` | `"/tools/registry.json"` (`str`) | JSON registry file pinning each tool's path, intent, version, and SHA-256. |
| `TEMPLATE_FILENAME` | `"agent_tool_template"` (`str`) | Template filename constant (not otherwise used by the code below). |
| `MAX_TOOL_BYTES` | `32768` (`int`) | Maximum size of a generated tool source (32 KiB); `validate()` returns `"too_large"` above this. |
| `DEDUP_THRESHOLD` | `0.5` (`float`) | Minimum intent-overlap score for a registry/built-in tool to be considered a match. |
| `ALLOWED_IMPORTS` | tuple of `str` | Import allowlist enforced by `validate()` (`agent_os`, `gui`, `fs`, `audit`, `json`, `struct`, `time`, `math`, `re`, `_os`, `_llm`, `_agent`, `_audit`, `_crypto`). |
| `DANGEROUS_TOKENS` | tuple of `str` | Substrings rejected by `validate()`: `exec(`, `eval(`, `compile(`, `__import__(`. (`open(` was on the list until the port gained a whole-file `open()` builtin, 2026-10-26; writes still pass the FsWrite capability gate.) |
| `SYSTEM_PROMPT` | `str` | LLM system prompt used by `generate()`; encodes the Tool-class contract, allowlist, and 32 KiB limit. |
| `ANSWERING_SYSTEM_PROMPT` | `str` | Compact runtime system prompt for local (TinyLlama-class) on-device models. |
| `ANSWERING_SYSTEM_PROMPT_REMOTE` | `str` | Remote-path prompt adding the `<thought>/<reasoning>/<answer>` chain-of-thought envelope recognised by the kernel's `agent_tag_scanner`. |
| `AGENT_DOC_PATHS` | tuple of `str` | Agent-resource documents (`instructions.md`, `planning.md`, `policy.md`, `kernel-api.md`, `recipes.md`) ingested by `bootstrap_agent()`; paths live under `/system/docs/agent-resources/`. |
| `_REGISTRY` | `Registry` (private) | Module-level registry singleton used by `find`/`request`/`run`/`remove`/`list_tools`. |
| `_BUILTIN_TOOLS` | `dict` (private) | Built-in starter tools: `task_manager`, `note_keeper`, `timer`, each `(intent, source)` — served before any LLM call and used as generation exemplars. |
| `agent` | `_Facade` instance | Convenience facade so `from agent_os import agent` works: exposes `request`, `find`, `list` (→ `list_tools`), `knowledge_index`, `run`, `remove`, `help` as static methods. |

Retrieval-budget constants (private, surfaced through `context_budget()`):
`_ANSWER_CONTEXT_K = 6` (snippets per answer), `_ANSWER_SNIPPET_CHARS = 640`
(per-snippet character cap), `_ANSWER_MAX_TOKENS = 512` (output token budget).
Sized so system prompt + 6 snippets + question fit the local engine's 2048-token
context.

## Functions

### `bootstrap_agent(persist=True)`

- **Signature:** `bootstrap_agent(persist=True)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `persist` | `bool` | `True` | Save the knowledge index to disk after ingestion. |

- **Returns:** `int` — number of documents successfully ingested.
- **Errors:** None — missing documents are skipped silently; save failures swallowed.
- Loads the `AGENT_DOC_PATHS` documents into the RAG knowledge index (idempotent per `doc_id`); for deployments shipping only a subset of the docs.

### `context_budget()`

- **Signature:** `context_budget()`
- **Parameters:** None.
- **Returns:** `dict` with keys `k` (int), `snippet_chars` (int), `max_output_tokens` (int), `est_prompt_tokens` (int, chars/4 heuristic), `knowledge_count` (int, current RAG chunk count or 0 if the index is unavailable).
- **Errors:** None — returns 0 for `knowledge_count` on any RAG failure.
- Lets callers verify the answering agent's retrieval fits the model context before changing the constants.

### `answer(question, k=_ANSWER_CONTEXT_K, max_tokens=_ANSWER_MAX_TOKENS)`

- **Signature:** `answer(question, k=6, max_tokens=512)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `question` | `str` (coerced) | — | Operator question; stripped; empty returns `""`. |
  | `k` | `int` | `6` (`_ANSWER_CONTEXT_K`) | Number of RAG snippets to retrieve. |
  | `max_tokens` | `int` | `512` (`_ANSWER_MAX_TOKENS`) | Output token budget passed to `_llm.chat`. |

- **Returns:** `str` — the model's answer, typically ending with a `Source: <doc_id>` or `Source: model` citation.
- **Errors:** Returns an error string (never raises): `"agent: inference failed (<exc>)."` or `"agent: model returned no text."` — both audited (`agent_answer_failed` / `agent_answer_empty`).
- Selects the compact local prompt vs. the structured CoT remote prompt by probing `_llm.is_remote_active()`; routes through the priority-aware `_llm.chat` dispatcher (remote-first by default). Emits `agent_answer_ok` audit on success.

### `aio.chat(...)` / `aio.answer(...)` (asyncio)

- **Signature:** `await agent_os.aio.chat(user)` or `await agent_os.aio.chat(system, user, max_tokens=2048)`; `await agent_os.aio.answer(question, k=6, max_tokens=512)`
- `chat` is the awaitable form of the native `_llm.chat` (same arguments, same `RuntimeError`s); `answer` is the awaitable form of `answer()`.
- Other [`asyncio`](asyncio.md) tasks get a turn between two words while the **local** model writes. A remote model is one blocking network exchange, and the retrieval step of `answer` does not yield either.
- One model or voice call runs at a time: these calls and `voice.aio` share one lock, so a second task waits for the first. Keep the other tasks short - they run inside the model's loop.
- Native: `_llm.chat(system, user, max_tokens, tick)` - `tick` is called between tokens; an exception it raises stops the answer and is re-raised. Board-unverified (2026-12-14; QEMU has no loaded model).

### `knowledge_index(auto_load=False)`

- **Signature:** `knowledge_index(auto_load=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `auto_load` | `bool` | `False` | Load persisted index state from disk at construction. |

- **Returns:** `KnowledgeIndex` — a new wrapper instance (not a singleton).
- **Errors:** `RuntimeError` if the native `_rag` module is unavailable on this build.

### `validate(source)`

- **Signature:** `validate(source)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `source` | `str` | — | Candidate MicroPython tool source. |

- **Returns:** `None` if valid; otherwise a string error code: `"too_large"`, `"bad_import:<mods>"`, `"dangerous_call:<tokens>"`, `"missing_class_Tool"`, `"missing_run_method"`, or `"missing_name_or_description"`.
- **Errors:** None (error codes returned, not raised).
- String-scan based (no AST — deliberate, see source comment): enforces `MAX_TOOL_BYTES`, `ALLOWED_IMPORTS`, `DANGEROUS_TOKENS`, and the `class Tool` / `run` / `name`+`description` shape.

### `generate(description, max_tokens=4096)`

- **Signature:** `generate(description, max_tokens=4096)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `description` | `str` | — | Plain-English tool request, embedded in the user prompt. |
  | `max_tokens` | `int` | `4096` | Output token budget for the LLM. |

- **Returns:** `str` — generated module source with leading/trailing markdown fences stripped.
- **Errors:** Propagates exceptions from `_llm.chat` (inference/config failures).
- FFI bridge to `_llm.chat` with the module-level `SYSTEM_PROMPT`.

### `find(description)`

- **Signature:** `find(description)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `description` | `str` | — | Plain-English description; tokenised and overlap-scored against stored intents. |

- **Returns:** `ToolHandle` for the best registry or built-in match, or `None`.
- **Errors:** None — falls back gracefully (see notes).
- Search order: on-disk registry first, then `_BUILTIN_TOOLS`; disk wins ties. On `OSError` reading the tool source, or on SHA-256 hash mismatch (audited as `agent_tool_hash_mismatch`), falls back to the built-in match. No `ManageAgents` requirement (read-only).

### `request(description)`

- **Signature:** `request(description)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `description` | `str` | — | Plain-English description of the tool to find or build. |

- **Returns:** `ToolHandle` for the reused or newly created tool.
- **Errors:** `PermissionError` if the caller lacks ManageAgents (audited `agent_tool_rejected:rbac_denied`); `RuntimeError` on validation rejection (`agent.request: rejected (<code>)`) or unresolvable name collision; propagates `OSError` from the source write (audited `agent_tool_write_failed`).
- Find-or-create: reuses a matching tool (audited `agent_tool_reused`) or generates, validates, writes `/tools/<name>.py`, registers with SHA-256 pin, and audits `agent_tool_created`. Name comes from the generated `name = "..."` attribute, else a sanitised description; collisions get `_2`…`_9` suffixes.

### `list_tools()`

- **Signature:** `list_tools()`
- **Parameters:** None.
- **Returns:** `list` of `dict` with keys `name`, `intent`, `version`, `size`, `builtin` — registry tools plus built-ins not overridden on disk.
- **Errors:** None.
- Read-only; no ManageAgents requirement.

### `run(name, *args, **kwargs)`

- **Signature:** `run(name, *args, **kwargs)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `name` | `str` | — | Tool name as registered (or a built-in name). |
  | `*args` | — | — | Extra positional values, passed to the tool as `payload["_args"]` (a list). |
  | `**kwargs` | — | — | Keyword arguments merged into the `args` dict given to `Tool.run(args)`. |

- **Returns:** Whatever the tool's `run(self, args)` returns.
- **Errors:** `KeyError` if no such tool exists; `FileNotFoundError` if the registry entry's source file is missing; `RuntimeError` on hash mismatch (audited `agent_tool_tampered`) or if the source has no `Tool` class.
- Loads registry source (verifying the SHA-256 pin) or built-in source, then `exec`s it in a fresh namespace and instantiates `Tool()`. Audits `agent_tool_run` on success.

### `remove(name)`

- **Signature:** `remove(name)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `name` | `str` | — | Tool name to uninstall. |

- **Returns:** `bool` — `True` if a registry entry was removed, `False` if the tool was not registered.
- **Errors:** `PermissionError` if the caller lacks ManageAgents.
- Admin-only: deletes the source file (missing file tolerated) and drops the registry row; audits `agent_tool_removed`.

### `help()`

- **Signature:** `help()`
- **Parameters:** None.
- **Returns:** `str` — the capabilities catalog (`_CAPABILITIES_DOC`): available `agent.*` calls, the import allowlist, state/source conventions, and LLM backend options.
- **Errors:** None.

## Classes

### `KnowledgeIndex`

High-level wrapper around the kernel-native hybrid vector/graph store (`_rag` FFI).

#### `__init__(auto_load=False)`

- **Signature:** `__init__(auto_load=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `auto_load` | `bool` | `False` | Call `load()` at construction to restore persisted index state. |

- **Errors:** `RuntimeError` if the native `_rag` module is unavailable.

#### `add_text(doc_id, text, persist=False)`

- **Signature:** `add_text(doc_id, text, persist=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `doc_id` | `str` (coerced, stripped) | — | Document identifier; must be non-empty. |
  | `text` | `str` / `bytes` (coerced to `bytes`) | — | Content to index. |
  | `persist` | `bool` | `False` | Save the index to disk after adding. |

- **Returns:** `int` — number of chunks added (from `_rag.index_text`).
- **Errors:** `ValueError` if `doc_id` is empty.

#### `add_file(path, doc_id=None, persist=False)`

- **Signature:** `add_file(path, doc_id=None, persist=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `path` | `str` | — | File path read via `_os.read_text`. |
  | `doc_id` | `str` / `None` | `None` (uses `path`) | Document identifier for the indexed content. |
  | `persist` | `bool` | `False` | Save the index to disk after adding. |

- **Returns:** `int` — number of chunks added.
- **Errors:** Propagates the `_os.read_text` failure if the file cannot be read.

#### `query(text, k=4)`

- **Signature:** `query(text, k=4)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `text` | `str` | — | Query string for vector retrieval. |
  | `k` | `int` | `4` | Number of snippets to return. |

- **Returns:** `list` of `dict` with keys `id` (`str`) and `text` (`str`, bytes decoded UTF-8 with latin-1 fallback).

#### `query_graph(text, k=4)`

- **Signature:** `query_graph(text, k=4)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `text` | `str` | — | Query string for graph retrieval. |
  | `k` | `int` | `4` | Number of snippets to return. |

- **Returns:** `list` of `dict` with keys `id` and `text` (same shape as `query`).

#### `save()`

- **Signature:** `save()`
- **Parameters:** None.
- **Returns:** `bool` — success of the native persist call.

#### `load()`

- **Signature:** `load()`
- **Parameters:** None.
- **Returns:** `bool` — success of the native restore call.

#### `clear()`

- **Signature:** `clear()`
- **Parameters:** None.
- **Returns:** `None`.
- Removes all chunks from the in-memory index.

#### `count()`

- **Signature:** `count()`
- **Parameters:** None.
- **Returns:** `int` — number of chunks currently in the index.

### `Registry`

JSON-file backed tool registry (module-level `_REGISTRY` singleton backs the
public API; instances are usable standalone).

#### `__init__()`

- **Signature:** `__init__()`
- **Parameters:** None.
- **Errors:** None.

#### `load()`

- **Signature:** `load()`
- **Parameters:** None.
- **Returns:** `None`.
- **Errors:** None.
- Idempotent (no-op once loaded). Missing `/tools/registry.json` → empty list; corrupt JSON is backed up to `registry.json.bad` and the registry starts clean.

#### `save()`

- **Signature:** `save()`
- **Parameters:** None.
- **Returns:** `None`.
- **Errors:** None (write failures swallowed).
- Writes `{"version": 1, "tools": [...]}` to `REGISTRY_PATH`.

#### `find_by_name(name)`

- **Signature:** `find_by_name(name)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `name` | `str` | — | Tool name to look up. |

- **Returns:** the tool entry `dict`, or `None`.

#### `add(entry)`

- **Signature:** `add(entry)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `entry` | `dict` | — | Tool entry; must contain `"name"`. Replaces an existing entry with the same name. |

- **Returns:** `None` (saves the registry as a side effect).

#### `remove(name)`

- **Signature:** `remove(name)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `name` | `str` | — | Tool name to drop. |

- **Returns:** `bool` — `True` if an entry was removed (saves on change).

#### `list()`

- **Signature:** `list()`
- **Parameters:** None.
- **Returns:** `list` — shallow copy of the tool entry dicts.

### `ToolHandle`

Lightweight reference to a found/created tool: registry `entry` plus its `source`.

#### `__init__(entry, source)`

- **Signature:** `__init__(entry, source)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `entry` | `dict` | — | Registry-style entry (`name`, `intent`, `path`, `tool_version`, `sha256`, `size`, `builtin`, …). |
  | `source` | `str` | — | The tool's Python source text. |

#### `name` (attribute)

- **Returns:** `str` — `entry["name"]`.

#### `description` (attribute)

- **Returns:** `str` — `entry.get("intent", "")`. Both are plain attributes set in `__init__` (the port is built without `property`).

#### `__repr__()`

- **Returns:** `str` — `"<ToolHandle <name> v<tool_version>>"`.

## Example

```python
import agent_os

# One-time: ingest the agent-resource docs into the RAG index.
agent_os.bootstrap_agent()

# Answer an operator question (RAG-grounded, priority-aware LLM dispatch).
print(agent_os.answer("How do I rotate the audit signing key?"))

# Find or build a tool. Requires the ManageAgents capability.
handle = agent_os.request("a task manager")
print(handle)            # <ToolHandle task_manager v1>
result = agent_os.run(handle.name, op="add", title="File quarterly report")

# Inspect what is installed (registry + built-ins).
for t in agent_os.list_tools():
    print(t["name"], t["intent"], "builtin=" + str(t["builtin"]))

# Uninstall (admin).
agent_os.remove("task_manager")
```

Equivalent facade form: `from agent_os import agent` then `agent.request(...)`,
`agent.find(...)`, `agent.list()`, `agent.run(...)`, etc.
