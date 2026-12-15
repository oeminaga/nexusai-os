# `langchain` — lightweight LangChain-style prompts, chains, memory, and vector-store shims

- **Source:** `micropython_port/langchain.py`
- **Import:** `import langchain`
- **Native FFI:** optional `import _rag` — when present, `InMemoryVectorStore` indexes and queries through the kernel's native RAG service (`index_text`, `query`, `query_graph`); when absent it falls back to a pure-Python token/vector store. All other parts are pure Python.
- **Category:** Agent & AI

## Overview

A from-scratch, MicroPython-compatible subset of the LangChain API surface: message schema, prompt templates, output parsers, chain combinators, conversation memory, in-memory vector stores (flat and graph-augmented), text splitters, deterministic hash embeddings, tools, and the LCEL `Runnable` pipe operator. All network-backed LLM/embedding entry points (`OpenAI`, `Anthropic`, `Cohere`, `ChatOpenAI.predict_messages`, `AgentExecutor.run`, `Embeddings.embed_query`) raise `LLMNetworkError` or `NotImplementedError` — the file's header states "All network/model calls raise NotImplementedError on bare-metal" and points local inference at the `onnx` module. MicroPython constraints are honored: no `@property`, no `set()`, no `collections`; builtins are aliased to module-private names (`_bstr`, `_blist`, …) so they survive aggressive renaming. There are no feature gates or capability checks beyond the optional `_rag` import.

## Constants and module variables

None. (Module-level names `_bstr`, `_blist`, `_bbytes`, `_blen`, `_bmin`, `_brange`, `_bdict`, `_bisinstance` are private aliases of builtins; `_native_rag` holds the optional `_rag` FFI module or `None`.)

## Functions

### `tool(func=None, name=None, description=None, return_direct=False)`

- **Signature:** `tool(func=None, name=None, description=None, return_direct=False)`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `func` | callable | `None` | Function to wrap. If `None`, returns the inner wrapper (bare-decorator form). |
| `name` | str | `None` | Tool name; defaults to `func.__name__`. |
| `description` | str | `None` | Tool description; defaults to `func.__doc__` or `''`. |
| `return_direct` | bool | `False` | Accepted for API compatibility; **ignored** — not stored on the tool. |

- **Returns:** a `BaseTool` subclass instance whose `run` is bound to `func` and whose `name`/`description` are set.
- **Errors:** none. Note: if `func.__name__`/`__doc__` are unavailable (e.g. a bound method) attribute access can fail.
- Note: `return_direct` is parsed but dropped — behavior differs from CPython LangChain.

## Classes

### Exceptions

#### `LangChainError(Exception)`
Base exception for langchain shim errors. No additional members.

#### `OutputParserException(Exception)`
Raised by `JsonOutputParser.parse` when the input does not start with `{` or `[`. No additional members.

#### `LLMNetworkError(LangChainError)`
Raised by all LLM/agent entry points that would need network or model access. Message text consistently notes the call is unavailable on bare-metal NexusAI OS.

### Message schema

#### `HumanMessage(content, name=None, additional_kwargs=None)`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `content` | any (coerced to str) | — | Message text. |
| `name` | str | `None` | Optional sender name. |
| `additional_kwargs` | dict | `None` → `{}` | Extra payload. |

- **Attributes:** `content` (str), `name`, `additional_kwargs` (dict), `type` = `'human'`.
- **Returns:** n/a. `__repr__` → `HumanMessage("<first 40 chars>")`.
- **Errors:** none.

#### `AIMessage(content, name=None, additional_kwargs=None)`
Same shape as `HumanMessage`; `type` = `'ai'`.

#### `SystemMessage(content, name=None, additional_kwargs=None)`
Same shape as `HumanMessage`; `type` = `'system'`.

#### `FunctionMessage(content, name, additional_kwargs=None)`
- **Parameters:** `content` (coerced to str), `name` (required), `additional_kwargs` (ignored — not stored).
- **Attributes:** `content`, `name`, `type` = `'function'`.
- Note: unlike the other message classes, `additional_kwargs` is accepted but discarded.

#### `ChatMessage(content, role, additional_kwargs=None)`
- **Parameters:** `content` (coerced to str), `role` (required), `additional_kwargs` (ignored — not stored).
- **Attributes:** `content`, `role`, `type` = `'chat'`.

#### `Document(page_content='', metadata=None)`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `page_content` | any (coerced to str) | `''` | Document body text. |
| `metadata` | dict | `None` → `{}` | Arbitrary metadata dict. |

- **Attributes:** `page_content`, `metadata`. `__repr__` → `Document(page_content="<first 40 chars>")`.

#### `LLMResult(generations=None, llm_output=None)`
- **Parameters:** `generations` (list, default `[]`), `llm_output` (dict, default `{}`). Both are shallow-copied into new `list`/`dict`.

#### `Generation(text='', generation_info=None)`
- **Parameters:** `text` (coerced to str, default `''`), `generation_info` (default `{}`).

### Prompt templates

#### `BasePromptTemplate(template='', input_variables=None, partial_variables=None, template_format='f-string')`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `template` | str | `''` | Template string; `{var}` placeholders are replaced literally. |
| `input_variables` | list | `[]` | Names of expected variables (informational only — no validation). |
| `partial_variables` | dict | `{}` | Variables pre-bound via `partial()`. |
| `template_format` | str | `'f-string'` | Accepted for compatibility; rendering is always literal `{var}` replacement, not f-string evaluation. |

- **Methods:**

##### `format(**kwargs)`
- **Returns:** rendered template string — every `{key}` in the template is replaced with `str(value)` for keys in `partial_variables` merged with `kwargs`.
- **Errors:** none; unknown variables are left as-is.

##### `format_messages(**kwargs)`
- **Returns:** `[HumanMessage(self.format(**kwargs))]` — a single-element list.

##### `partial(**kwargs)`
- **Returns:** a new `PromptTemplate` with the given variables merged into `partial_variables` and removed from `input_variables`.

##### `__repr__()`
- Returns `PromptTemplate(template="<first 40 chars>")`.

#### `PromptTemplate(template='', input_variables=None, partial_variables=None, template_format='f-string')`
Subclass of `BasePromptTemplate`; same constructor.

- **Methods:**

##### `from_template(template, **kwargs)` — static
- **Parameters:** `template` (str); extra kwargs forwarded to the constructor.
- **Returns:** a `PromptTemplate` whose `input_variables` are the unique `{name}` placeholders found by scanning for `{`…`}` pairs (first `}` after each `{`; no nested/brace-format support).
- Note: this is a `@staticmethod`, matching CPython usage `PromptTemplate.from_template(...)`.

##### `predict(**kwargs)`
- **STUB** — raises `NotImplementedError("LLM call unavailable on bare-metal NexusAI OS.")`.

#### `ChatPromptTemplate(messages=None, **kwargs)`
- **Constructor:** `ChatPromptTemplate(messages=None, **kwargs)` — `messages` is a list of `(role, template)` tuples or nested prompt templates; remaining kwargs go to `BasePromptTemplate` (where `template` defaults to `''`).
- **Methods:**

##### `from_messages(messages)` — static
- Returns `ChatPromptTemplate(messages=messages)`.

##### `format_messages(**kwargs)`
- **Returns:** list of message objects. Each tuple `(role, tmpl)` is rendered with literal `{var}` replacement and mapped by role: `'system'` → `SystemMessage`, `'human'`/`'user'` → `HumanMessage`, `'ai'`/`'assistant'` → `AIMessage`, anything else → `HumanMessage`. Items with a `format_messages` method are expanded; other items are passed through unchanged.
- **Errors:** none.

#### `FewShotPromptTemplate(examples=None, example_prompt=None, prefix='', suffix='', input_variables=None, example_separator='\n\n', **kwargs)`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `examples` | list | `[]` | Example dicts, each rendered through `example_prompt`. |
| `example_prompt` | PromptTemplate | `None` | Template used to render each example. |
| `prefix` | str | `''` | Prepended verbatim (stored as `self.template`). |
| `suffix` | str | `''` | Appended last, then `{var}`-replaced with the call kwargs. |
| `input_variables` | list | `[]` | Informational only. |
| `example_separator` | str | `'\n\n'` | Joined between prefix, rendered examples, and suffix. |

- **Methods:**

##### `format(**kwargs)`
- **Returns:** `prefix + separator + each rendered example + separator + suffix`, with `{var}` replacement applied to the joined string. Empty parts are dropped.
- Note: ignores `partial_variables`; only call-time kwargs are substituted.

### Output parsers

#### `BaseOutputParser()`
- **Methods:**

##### `parse(text)`
- Returns `text` unchanged (identity).

##### `get_format_instructions()`
- Returns `''`.

##### `__call__(text)`
- Returns `self.parse(text)`.

#### `StrOutputParser()`
- **`parse(text)`** — returns `str(text).strip()`.
- **`get_format_instructions()`** — returns `''`.

#### `CommaSeparatedListOutputParser()`
- **`parse(text)`** — returns `[item.strip() for item in str(text).split(',')]`.
- **`get_format_instructions()`** — returns `'Your response should be a comma-separated list.'`.

#### `JsonOutputParser()`
- **`parse(text)`** — if the stripped text starts with `{` it is decoded by `_parse_json_object`; if it starts with `[` by `_parse_json_array`.
- **`get_format_instructions()`** — returns `'Respond with valid JSON.'`.
- **Errors:** raises `OutputParserException('Expected JSON, got: <first 40 chars>')` if the text starts with neither.
- Note: the decoder is a minimal hand-rolled parser — flat objects only ("no nested objects in values" per its docstring), comma-split key/value pairs, `"`/`'` quotes stripped, `true`/`false`/`null` mapped, integers parsed, everything else kept as string. Behavior differs significantly from CPython's `json.loads`-based parser.

### LLMs

#### `BaseLLM(**kwargs)`
- **Constructor:** `BaseLLM(**kwargs)` — reads `model_name` (default `'unknown'`), `temperature` (default `0.7`), `max_tokens` (default `256`) from kwargs; the full kwargs dict is stored as `self._kwargs`.

- **Methods:**

##### `predict(text, **kwargs)`
- **STUB** — raises `LLMNetworkError("LLM inference requires network/model access unavailable on bare-metal NexusAI OS. Use the onnx module for local inference.")`.

##### `generate(prompts, **kwargs)`
- **STUB** — raises `LLMNetworkError("LLM inference unavailable on bare-metal NexusAI OS")`.

##### `__call__(prompt, **kwargs)`
- Returns `self.predict(prompt, **kwargs)` (which raises).

##### `__or__(other)`
- Returns `_LLMChain(self, other)` — enables `llm | parser` pipe syntax (private chain class; see `Runnable.__or__`).

#### `FakeLLM(responses=None, **kwargs)`
Deterministic stub LLM for offline prompt testing. Constructor takes `responses` (list, default `['<FakeLLM response>']`).

- **`predict(text, **kwargs)`** — returns `responses[i % len(responses)]`, advancing an internal counter each call (cycles through the list).
- **`generate(prompts, **kwargs)`** — returns `LLMResult(generations=[[Generation(text=self.predict(p))] for p in prompts])`.

#### `OpenAI(BaseLLM)`
**STUB** — `pass`; inherits `BaseLLM`. Any call raises `LLMNetworkError`.

#### `ChatOpenAI(BaseLLM)`
Constructor inherits `BaseLLM(**kwargs)`.

- **`predict_messages(messages, **kwargs)`** — **STUB**, raises `LLMNetworkError("Network unavailable on bare-metal NexusAI OS")`. Other methods inherited (raise `LLMNetworkError`).

#### `FakeListChatModel(responses=None, **kwargs)`
Stub chat model cycling through `responses` (default `['<FakeListChatModel response>']`).

- **`predict(text, **kwargs)`** — same cycling behavior as `FakeLLM.predict`.
- **`predict_messages(messages, **kwargs)`** — returns `AIMessage(self.predict(''))`.

#### `Anthropic(BaseLLM)`, `Cohere(BaseLLM)`, `HuggingFacePipeline(BaseLLM)`
**STUBs** — each is `pass`; inherit `BaseLLM`, so calls raise `LLMNetworkError`.

### Chains

#### `LLMChain(llm, prompt, output_key='text', output_parser=None, verbose=False, **kwargs)`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `llm` | BaseLLM | — | Model to call (e.g. `FakeLLM`). |
| `prompt` | PromptTemplate | — | Prompt template to render. |
| `output_key` | str | `'text'` | Stored but unused by `run`/`predict`. |
| `output_parser` | BaseOutputParser | `None` → `StrOutputParser()` | Stored but never applied. |
| `verbose` | bool | `False` | Stored, no effect. |

- **Methods:**

##### `run(**kwargs)`
- **Returns:** `self.llm.predict(self.prompt.format(**kwargs))` — a string.
- **Errors:** propagates whatever `llm.predict` raises (e.g. `LLMNetworkError` for real models).

##### `predict(**kwargs)` — alias of `run`.

##### `__call__(inputs, **kwargs)`
- **Returns:** `{'text': self.run(**inputs)}` — dict form; the key is always `'text'`, ignoring `output_key`.

##### `invoke(inputs, **kwargs)` — alias of `__call__`.

#### `SimpleSequentialChain(chains, verbose=False)`
- **Constructor:** `chains` (list of chains, each having `.run(str) -> str`), `verbose` (stored, no effect).
- **`run(input_str)`** — feeds the string through each chain in order; returns the final string.
- Note: chains that only accept `run(**kwargs)` dict-style will fail here; each chain must accept a single positional string.

#### `SequentialChain(chains, input_variables, output_variables, verbose=False)`
- **Constructor:** `chains` (list of callables taking/returning dicts), `input_variables` (list, stored), `output_variables` (list of keys to return).
- **`__call__(inputs, **kwargs)`** — seeds a context dict from `inputs`, calls each chain with the current context, and merges dict results into the context. Returns `{k: ctx.get(k, '') for k in self.output_variables}` (`''` for missing keys).
- Note: `verbose` is accepted but not stored (no effect).

#### `TransformChain(transform, input_variables, output_variables)`
- **Constructor:** `transform` (callable taking the full inputs dict), `input_variables`/`output_variables` (stored, informational).
- **`__call__(inputs, **kwargs)`** — returns `self._fn(inputs)`.

### Memory

#### `ConversationBufferMemory(memory_key='history', human_prefix='Human', ai_prefix='AI', return_messages=False, **kwargs)`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `memory_key` | str | `'history'` | Key used in `load_memory_variables` output. |
| `human_prefix` | str | `'Human'` | Accepted but unused (hard-coded `'Human: '` in output). |
| `ai_prefix` | str | `'AI'` | Accepted but unused (hard-coded `'AI: '` in output). |
| `return_messages` | bool | `False` | Return message objects instead of a transcript string. |

- **Methods:**

##### `save_context(inputs, outputs)`
- Appends `(HumanMessage(inputs.get('input', '')), AIMessage(first value of outputs or ''))` to `self.chat_memory`. `outputs` must be a non-empty dict; an empty dict raises `IndexError` from `list(outputs.keys())[0]`.

##### `load_memory_variables(inputs)`
- **Returns:** `{memory_key: msgs}` where `msgs` is the flat list of `HumanMessage`/`AIMessage` objects if `return_messages` else a `'\n'`-joined `"Human: …"` / `"AI: …"` transcript.

##### `clear()`
- Empties `chat_memory`.

#### `ConversationSummaryMemory(llm, **kwargs)`
Subclass of `ConversationBufferMemory`; stores `self.llm = llm`. **STUB for the summarization behavior** — no summarization is ever performed; it behaves exactly like the buffer memory regardless of the LLM. `ConversationBufferMemory.__init__` is invoked with only `**kwargs`, so the `llm` parameter must be passed positionally/by-name distinct from buffer kwargs.

#### `ConversationBufferWindowMemory(k=5, **kwargs)`
Subclass of `ConversationBufferMemory` keeping only the last `k` exchanges.

- **`load_memory_variables(inputs)`** — returns the last `k*2` messages (flattened) from `self._messages` — **note:** this references `self._messages`, which is never initialized by this class or its parent (the parent uses `self.chat_memory`), so calling this method raises `AttributeError`. Effectively broken/stub as shipped.

### Vector stores and retrievers

#### `VectorStoreRetriever(vectorstore, search_kwargs=None)`
- **Constructor:** `vectorstore` (a `VectorStore`), `search_kwargs` (dict of extra kwargs for `similarity_search`, default `{}`).
- **Methods:**

##### `get_relevant_documents(query)`
- Returns `self.vectorstore.similarity_search(query, **self.search_kwargs)`.

##### `invoke(input, **kwargs)`
- If `input` is a dict, the query is `input.get('query', input.get('input', ''))`; otherwise `input` is the query. Merges `search_kwargs` with call kwargs and returns `similarity_search(query, **merged)`.

##### `__call__(input, **kwargs)` — alias of `invoke`.

#### `VectorStore()`
Abstract base; all methods **STUB**:

- **`similarity_search(query, k=4, **kwargs)`** — raises `NotImplementedError("Vectorstore search is unavailable without a concrete store")`.
- **`similarity_search_with_score(query, k=4, **kwargs)`** — raises `NotImplementedError("Unavailable on bare-metal NexusAI OS")`.
- **`add_documents(docs, **kwargs)`** — raises `NotImplementedError`.
- **`as_retriever(**kwargs)`** — builds a `VectorStoreRetriever`. If `search_kwargs` is in kwargs it is used as the base dict; a top-level `k` kwarg is copied into it when not already present.

#### `InMemoryVectorStore(embedding=None)`
Concrete in-memory store. Constructor: `embedding` (an `Embeddings` instance or `None` → a `DeterministicEmbeddings` is created lazily on first `add_documents` and then stored as `self.embedding`).

- **Backends:** when the `_rag` native module is available (`index_text`, `query`, `query_graph` all present), documents are indexed via `_rag.index_text(doc_id, content_bytes)` and queries go through `_rag.query`/`_rag.query_graph`; otherwise the pure-Python path tokenizes text and stores deterministic embedding vectors.

- **Class methods:**

##### `from_documents(docs, embedding=None, **kwargs)`
- Constructs a store and calls `add_documents(docs, **kwargs)`; returns the store.

##### `from_texts(texts, embedding=None, metadatas=None, **kwargs)`
- Zips `texts` with `metadatas` (shorter list padded with `{}`) into `Document`s and delegates to `from_documents`.

- **Instance methods:**

##### `add_texts(texts, metadatas=None, **kwargs)`
- Zips texts/metadatas into `Document`s and delegates to `add_documents`. Returns the list of assigned ids.

##### `add_documents(docs, **kwargs)`
- **Parameters:** `docs` (list of `Document` or objects with `page_content`/`metadata`, or plain strings); `ids` via `kwargs['ids']` (list; per-doc id override).
- Assigns each doc an id: `ids[i]` if given, else `metadata['id']`, else `metadata['_vector_id']`, else `'doc-<n>'` (running count). Stamps `metadata['id']` and `metadata['_vector_id']`. Native path: calls `_rag.index_text(doc_id, content.encode('utf-8'))`. Pure path: appends token list and embedding vector. Returns the list of doc ids.

##### `similarity_search_with_score(query, k=4, **kwargs)`
- **Native path:** docs come from `_rag.query(query, fetch_k)` with `fetch_k` clamped to `[4, 6]` and raised to at least 4 regardless of `k`; scores are synthetic descending floats (`len(docs)`, `len(docs)-1`, …).
- **Pure path:** tokenizes the query, embeds it, and scores every stored doc as `0.85 * cosine_similarity + 0.15 * token_overlap` (cosine over raw stored vectors — the store pre-normalizes vectors at insert time). Returns the top-`k` `(doc, score)` list sorted descending.
- **Returns:** list of `(Document, float)` tuples.

##### `similarity_search(query, k=4, **kwargs)`
- Returns just the documents (first elements) of `similarity_search_with_score`.

#### `FAISS(InMemoryVectorStore)`, `Chroma(InMemoryVectorStore)`
**STUB aliases** — `pass` subclasses; no FAISS/Chroma functionality, they are the in-memory store under those names.

### Graph store

#### `GraphNode(node_id, text='', metadata=None, document=None)`
- **Parameters:** `node_id` (coerced to str), `text` (default `''`), `metadata` (dict), `document` (optional attached `Document`).
- **Attributes:** `id`, `text`, `metadata`, `document`. `__repr__` → `GraphNode(id="…")`.

#### `GraphEdge(source, target, relation='related_to', metadata=None)`
- **Parameters:** `source`, `target` (node ids, coerced to str), `relation` (default `'related_to'`), `metadata` (dict).
- **Attributes:** `source`, `target`, `relation`, `metadata`. `__repr__` → `GraphEdge(src->dst, relation="…")`.

#### `GraphStore()`
Abstract base; all methods **STUB** (each raises `NotImplementedError('Unavailable on bare-metal NexusAI OS')`):
- `add_node(node_id, text='', metadata=None, document=None)`
- `add_edge(source, target, relation='related_to', metadata=None)`
- `neighbors(node_id, relation=None, direction='both')`

#### `InMemoryGraphStore()`
Concrete in-memory graph (list of `GraphNode`s and `GraphEdge`s).

- **`add_node(node_id, text='', metadata=None, document=None)`** — creates the node if unknown; otherwise merges: replaces `text` if non-empty, merges `metadata` dicts, replaces `document` if not `None`. Returns the `GraphNode`.

- **`add_document(doc, node_id=None)`** — coerces `doc` to `Document`; node id from `node_id`, else `metadata['id']`, else `metadata['_vector_id']`, else `'node-<count>'`; stamps `metadata['_graph_node_id']`; stores the document on the node. Returns the node.

- **`add_edge(source, target, relation='related_to', metadata=None)`** — auto-creates missing endpoint nodes (empty text). If an identical `(source, target, relation)` edge exists, merges metadata into it and returns it; otherwise appends a new `GraphEdge`. Returns the edge.

- **`get_node(node_id)`** — returns the `GraphNode` or `None`.

- **`neighbors(node_id, relation=None, direction='both')`** — returns the unique neighbor `GraphNode`s. `direction` is `'out'` (edges where node is source), `'in'` (target), or `'both'` (default); `relation` filters by exact relation string.

- **`traverse(node_id, depth=1, relation=None)`** — BFS out to `depth` hops (both directions, deduplicated, excluding the start node). Returns list of `GraphNode`s.

- **`documents_for_nodes(node_ids)`** — returns each node's attached `document`, or a `Document(node.text, node.metadata)` synthesized for nodes without one; unknown ids are skipped.

#### `InMemoryGraphVectorStore(embedding=None)`
Combines `InMemoryVectorStore` with an embedded `InMemoryGraphStore` (`self.graph`).

- **`add_documents(docs, **kwargs)`** — indexes docs in the vector store, then creates a graph node per doc (node id = doc id, stamped into `metadata['_graph_node_id']`). Also processes `kwargs['links']`: each item may be a `GraphEdge` or a `(source, target[, relation[, metadata]])` tuple/list (relation defaults to `'related_to'`). Returns the doc ids.

- **`add_edge(source, target, relation='related_to', metadata=None)`** — delegates to `self.graph.add_edge`.

- **`similarity_search_with_graph(query, k=4, depth=1, relation=None, **kwargs)`** — root docs from the native RAG graph query (if `_rag` present) or `similarity_search`; then, for each root doc, walks `graph.traverse(node_id, depth, relation)` and appends linked nodes' documents (deduplicated by `metadata['_graph_node_id']|_vector_id|id` + content identity). `depth <= 0` returns just the root docs. Returns a list of `Document`s.

### Text splitters

#### `RecursiveCharacterTextSplitter(chunk_size=1000, chunk_overlap=200, separators=None, **kwargs)`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `chunk_size` | int | `1000` | Maximum chunk length in characters. |
| `chunk_overlap` | int | `200` | Overlap between consecutive chunks (stride = `chunk_size - chunk_overlap`). |
| `separators` | list | `['\n\n', '\n', ' ', '']` | Accepted but **ignored** — splitting is purely positional. |

- **`split_text(text)`** — returns fixed-size slices `text[start:start+chunk_size]` advancing by `chunk_size - chunk_overlap` until the end of the string. No separator awareness.
- **`create_documents(texts, metadatas=None)`** — splits each text; every chunk of text `i` shares the metadata `metadatas[i]` (the same dict object, not a copy).
- **`split_documents(docs)`** — splits each `Document`, copying its metadata dict per chunk.

#### `CharacterTextSplitter(RecursiveCharacterTextSplitter)`
**STUB alias** — `pass`; identical behavior to the recursive splitter (including separator ignorance).

### Embeddings

#### `Embeddings()`
Abstract base.

- **`embed_documents(texts)`** — returns `[self.embed_query(t) for t in texts]`.
- **`embed_query(text)`** — **STUB**: raises `NotImplementedError("Embeddings require network on bare-metal NexusAI OS")`.

#### `DeterministicEmbeddings(dimensions=64, char_ngram_size=3, **kwargs)`
Pure-Python hashing embedding — no model, no network.

- **Constructor:** `dimensions` (int, coerced, clamped to minimum 8; default 64), `char_ngram_size` (int, coerced, default 3; `0` disables n-gram features).
- **`embed_query(text)`** — tokenizes (lowercase alphanumeric/`_` tokens plus `tok_i_tok_i+1` bigrams), hashes each token (FNV-1a 32-bit) into a slot `hash % dimensions` with sign from the low hash bit, weight `1.0` per token and `0.5` per character n-gram; the vector is L2-normalized before return.
- **`embed_documents(texts)`** — inherited list comprehension.

#### `LocalEmbeddings(DeterministicEmbeddings)`
**STUB alias** — `pass`; identical to `DeterministicEmbeddings`.

#### `OpenAIEmbeddings(model='text-embedding-3-small', **kwargs)`
Deterministic-hash embeddings under the OpenAI name (offline). Constructor stores `self.model` and sets `self.offline = True`; `embed_query` is the deterministic hashing implementation — **no network call is ever made**, unlike CPython.

#### `HuggingFaceEmbeddings(model_name='sentence-transformers/offline-hash', **kwargs)`
Same pattern: deterministic hashing, `self.offline = True`, default `model_name='sentence-transformers/offline-hash'`.

### Tools

#### `BaseTool()`
- **Class attributes:** `name = 'tool'`, `description = ''`.
- **`run(input, **kwargs)`** — **STUB**: raises `NotImplementedError("Tool '<name>' not implemented")`.
- **`__call__(input, **kwargs)`** — returns `self.run(input, **kwargs)`.
- **`arun(input, **kwargs)`** — **STUB**: raises `NotImplementedError("Async unavailable on bare-metal NexusAI OS")`.

### Agents

#### `AgentExecutor(agent, tools, verbose=False, max_iterations=15, handle_parsing_errors=False, **kwargs)`
- **Constructor:** `agent` (stored), `tools` (list), `verbose`, `max_iterations` (default 15, stored but unused — no loop exists), `handle_parsing_errors` (accepted, not stored).
- **Methods:**

##### `run(input, **kwargs)`
- **STUB** — raises `LLMNetworkError("Agent execution requires LLM (unavailable on bare-metal NexusAI OS)")`.

##### `invoke(inputs, **kwargs)` — returns `self.run(inputs.get('input', ''))` (raises).

##### `__call__(inputs, **kwargs)` — alias of `invoke`.

### Runnable interface (LCEL)

#### `Runnable()`
- **`invoke(input, config=None, **kwargs)`** — returns `input` unchanged (identity passthrough).
- **`batch(inputs, config=None, **kwargs)`** — list of `invoke` over `inputs`.
- **`__or__(other)`** — returns `_LLMChain(self, other)`, enabling `step1 | step2 | step3` pipes. `_LLMChain` is private; at runtime it applies each step by duck-typing: dict input → `format`/`format_messages`, str input → `predict`/`parse`, anything callable → called directly.

#### `RunnablePassthrough(assign=None)`
- **Constructor:** `assign` (dict merged into the output, default `{}`).
- **`invoke(input, config=None, **kwargs)`** — for dict input returns a copy with `assign` merged in; non-dict input is returned unchanged. `batch` inherited.

#### `RunnableLambda(func)`
- **Constructor:** `func` (callable).
- **`invoke(input, config=None, **kwargs)`** — returns `self._func(input)`. `batch` inherited.

#### `RunnableMap(steps)`
- **Constructor:** `steps` (dict of key → `Runnable`).
- **`invoke(input, config=None, **kwargs)`** — returns `{k: v.invoke(input) for k, v in steps.items()}`. `batch` inherited.

### Namespace classes (grouped re-exports)

To mimic CPython LangChain's submodule layout, the module defines plain classes used as namespaces (no instantiation needed). Each attribute is a direct alias of the class documented above:

| Namespace | Aliased members |
|-----------|-----------------|
| `llms` | `OpenAI`, `FakeLLM`, `HuggingFacePipeline` |
| `chat_models` | `ChatOpenAI`, `FakeListChatModel` |
| `schema` | `HumanMessage`, `AIMessage`, `SystemMessage`, `Document` |
| `prompts` | `PromptTemplate`, `ChatPromptTemplate`, `FewShotPromptTemplate` |
| `chains` | `LLMChain`, `SimpleSequentialChain`, `SequentialChain`, `TransformChain` |
| `memory` | `ConversationBufferMemory`, `ConversationSummaryMemory`, `ConversationBufferWindowMemory` |
| `output_parsers` | `StrOutputParser`, `CommaSeparatedListOutputParser`, `JsonOutputParser` |
| `text_splitter` | `RecursiveCharacterTextSplitter`, `CharacterTextSplitter` |
| `vectorstores` | `FAISS`, `Chroma`, `InMemoryVectorStore`, `InMemoryGraphVectorStore` |
| `embeddings` | `DeterministicEmbeddings`, `LocalEmbeddings`, `OpenAIEmbeddings`, `HuggingFaceEmbeddings` |
| `retrievers` | `VectorStoreRetriever` |
| `graphs` | `GraphNode`, `GraphEdge`, `InMemoryGraphStore`, `InMemoryGraphVectorStore` |
| `agents` | `AgentExecutor` |
| `tools` | `BaseTool` |
| `runnables` | `Runnable`, `RunnablePassthrough`, `RunnableLambda`, `RunnableMap` |

Notable absences vs. CPython layout: `schema.FunctionMessage`/`ChatMessage`/`LLMResult`/`Generation`, `graphs.GraphStore`, `embeddings.Embeddings`, and `VectorStore` are not re-exported in these namespaces; the `tool` decorator is not in `tools`; `tool()`-produced classes are not in `tools` either.

## Example

Based on the offline-assembly intent documented in the file header ("Useful for offline chain/prompt assembly before network ops"):

```python
import langchain

# Prompt assembly works fully offline.
prompt = langchain.PromptTemplate.from_template(
    "Summarize the following for a clinician: {note}")
assert prompt.format(note="BP 120/80") == \
    "Summarize the following for a clinician: BP 120/80"

# Test a chain end-to-end with the deterministic fake LLM.
llm = langchain.FakeLLM(responses=["stable", "review"])
chain = langchain.LLMChain(llm=llm, prompt=prompt)
print(chain.predict(note="afebrile, ambulating"))   # -> "stable"

# Offline RAG: local embeddings + in-memory store (+ native _rag if present).
from langchain import InMemoryVectorStore
store = InMemoryVectorStore.from_texts(
    ["patient is afebrile", "wound dressing changed"],
    metadatas=[{"ward": "A"}, {"ward": "B"}])
for doc in store.similarity_search("fever check", k=1):
    print(doc.page_content)

# Graph-augmented retrieval.
gstore = langchain.InMemoryGraphVectorStore()
gstore.add_documents([langchain.Document("diabetes type 2")],
                     links=[("diabetes type 2", "metformin", "treated_with")])
print(gstore.similarity_search_with_graph("diabetes", k=1, depth=1))

# Network-backed calls raise:
# langchain.OpenAI().predict("hi")  -> LLMNetworkError
```
